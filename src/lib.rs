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
        assert!(events
            .iter()
            .any(|e| e["ph"] == "X" && e["name"] == "api_bind"));
        assert!(events
            .iter()
            .any(|e| e["ph"] == "i" && e["name"] == "process_start"));
        assert!(events
            .iter()
            .any(|e| e["ph"] == "C" && e["name"] == "RSS (MB)"));
        assert!(events
            .iter()
            .any(|e| e["ph"] == "M" && e["name"] == "process_name"));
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
        assert!(
            alerts.is_empty(),
            "expected no RSS migration false positive: {alerts:?}"
        );
    }

    #[test]
    fn perfetto_export_and_flush_payload_parity_and_escaping() {
        let spans = vec![
            PerfSpan {
                session_id: "sid-\"1\"\\a\n\t\x01".into(),
                role: "service".into(),
                span: "init \"ok\"".into(),
                t_ms: 0.0,
                dur_ms: 0.0,
                rss_mb: 10.0,
                rss_delta_mb: 0.0,
                cpu_ms: 0.0,
                cycles: 0,
                tid: 0,
                detail: "line1\r\nline2\x08\x0c\x1f🚀".into(),
                ts: 1000,
            },
            PerfSpan {
                session_id: "sid-2".into(),
                role: "desktop".into(),
                span: "paint\\frame".into(),
                t_ms: 2.5,
                dur_ms: 3.25,
                rss_mb: 24.5,
                rss_delta_mb: 14.5,
                cpu_ms: 1.75,
                cycles: 99999,
                tid: 77,
                detail: "ok".into(),
                ts: 1001,
            },
            PerfSpan {
                session_id: "sid-3".into(),
                role: "service".into(),
                span: "nonfinite".into(),
                t_ms: 5.0,
                dur_ms: 1.0,
                rss_mb: f64::NAN,
                rss_delta_mb: f64::INFINITY,
                cpu_ms: f64::NEG_INFINITY,
                cycles: 1,
                tid: 42,
                detail: "".into(),
                ts: 1002,
            },
        ];

        // Reference DOM output matching the original serde_json::json! implementation.
        let mut expected_events = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for s in &spans {
            let pid: u64 = match s.role.as_str() {
                "service" | "daemon" => 1,
                "desktop" | "ui" | "screenshot" => 2,
                _ => 3,
            };
            let tid = if s.tid == 0 { 1 } else { s.tid & 0xFFFF_FFFF };
            if seen.insert((pid, s.role.as_str())) {
                expected_events.push(json!({
                    "ph": "M",
                    "name": "process_name",
                    "pid": pid,
                    "tid": 0,
                    "args": { "name": s.role },
                }));
            }
            let ts_us = (s.t_ms.max(0.0) * 1000.0) as u64;
            let args = json!({
                "session_id": s.session_id,
                "rss_mb": s.rss_mb,
                "rss_delta_mb": s.rss_delta_mb,
                "cpu_ms": s.cpu_ms,
                "cycles": s.cycles,
                "detail": s.detail,
            });
            if s.dur_ms > 0.0 {
                let dur_us = (s.dur_ms * 1000.0).max(1.0) as u64;
                expected_events.push(json!({
                    "ph": "X",
                    "name": s.span,
                    "cat": s.role,
                    "ts": ts_us,
                    "dur": dur_us,
                    "pid": pid,
                    "tid": tid,
                    "args": args,
                }));
            } else {
                expected_events.push(json!({
                    "ph": "i",
                    "s": "p",
                    "name": s.span,
                    "cat": s.role,
                    "ts": ts_us,
                    "pid": pid,
                    "tid": tid,
                    "args": args,
                }));
            }
            let end_ts_us = ts_us + (s.dur_ms.max(0.0) * 1000.0) as u64;
            expected_events.push(json!({
                "ph": "C",
                "name": "RSS (MB)",
                "ts": end_ts_us,
                "pid": pid,
                "args": { "rss_mb": s.rss_mb },
            }));
            expected_events.push(json!({
                "ph": "C",
                "name": "CPU (ms)",
                "ts": end_ts_us,
                "pid": pid,
                "args": { "cpu_ms": s.cpu_ms },
            }));
        }
        let expected_perfetto = json!({
            "displayTimeUnit": "ms",
            "traceEvents": expected_events,
        });
        let actual_perfetto: serde_json::Value =
            serde_json::from_str(&export_perfetto_json(&spans)).expect("valid perfetto JSON");
        assert_eq!(actual_perfetto, expected_perfetto);

        let expected_flush = json!({
            "session_id": "s\"1",
            "role": "service",
            "spans": spans.iter().map(|r| json!({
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
        });
        let actual_flush: serde_json::Value =
            serde_json::from_str(&span::format_flush_payload("s\"1", "service", &spans))
                .expect("valid flush JSON");
        assert_eq!(actual_flush, expected_flush);
    }

    #[test]
    fn build_lighthouse_report_bounds_history_deterministically() {
        let mut rows = Vec::new();
        for i in 0..20i64 {
            let ts = if (10..=14).contains(&i) { 500 } else { i * 10 };
            rows.push(PerfSpan {
                session_id: format!("sess-{i:02}"),
                role: "cli".into(),
                span: "work".into(),
                t_ms: 0.0,
                dur_ms: 5.0,
                rss_mb: 10.0 + i as f64,
                rss_delta_mb: 0.0,
                cpu_ms: 1.0,
                cycles: 100,
                tid: 1,
                detail: String::new(),
                ts,
            });
        }
        let report = build_lighthouse_report(
            "test-app",
            "cli",
            None,
            &[],
            Vec::new(),
            &rows,
            serde_json::Map::new(),
            100.0,
            &[],
        );
        let history = report["history"].as_array().expect("history array");
        assert_eq!(history.len(), 15);
        let sids: Vec<&str> = history
            .iter()
            .map(|h| h["session_id"].as_str().unwrap())
            .collect();
        // Top 5 tied at ts=500 ordered by ascending session_id, then ts=190..150, then 90..50.
        assert_eq!(
            sids,
            vec![
                "sess-10", "sess-11", "sess-12", "sess-13", "sess-14", "sess-19", "sess-18",
                "sess-17", "sess-16", "sess-15", "sess-09", "sess-08", "sess-07", "sess-06",
                "sess-05",
            ]
        );
    }
}
