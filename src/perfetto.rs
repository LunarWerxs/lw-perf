//! Chrome Trace / Perfetto JSON exporter (`https://ui.perfetto.dev`).

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::span::PerfSpan;

fn pid_for_role(role: &str) -> u64 {
    match role {
        "service" | "daemon" => 1,
        "desktop" | "ui" | "screenshot" => 2,
        _ => 3,
    }
}

pub fn export_perfetto_json(spans: &[PerfSpan]) -> String {
    let mut events: Vec<Value> = Vec::with_capacity(spans.len() * 3);
    let mut seen_roles: BTreeSet<(u64, String)> = BTreeSet::new();

    for s in spans {
        let pid = pid_for_role(&s.role);
        let tid = if s.tid == 0 { 1 } else { s.tid & 0xFFFF_FFFF };
        if seen_roles.insert((pid, s.role.clone())) {
            events.push(json!({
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
            events.push(json!({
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
            events.push(json!({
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
        events.push(json!({
            "ph": "C",
            "name": "RSS (MB)",
            "ts": end_ts_us,
            "pid": pid,
            "args": { "rss_mb": s.rss_mb },
        }));
        events.push(json!({
            "ph": "C",
            "name": "CPU (ms)",
            "ts": end_ts_us,
            "pid": pid,
            "args": { "cpu_ms": s.cpu_ms },
        }));
    }

    json!({
        "displayTimeUnit": "ms",
        "traceEvents": events,
    })
    .to_string()
}
