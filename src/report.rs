//! Lighthouse scoring, budget evaluation, regression detection, and JSON report builder.

use std::collections::{BTreeMap, BinaryHeap};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::os::{round2, sample_os_metrics};
use crate::span::{elapsed_ms, role as current_role, session_id as current_session_id, PerfSpan};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditRole {
    Primary,
    Secondary,
}

#[derive(Debug, Clone, Copy)]
pub struct AuditSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub span_name: &'static str,
    pub role: AuditRole,
    pub use_end_time: bool,
    pub pass_ms: f64,
    pub warn_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegressionAlert {
    pub span: String,
    pub role: String,
    pub current_ms: f64,
    pub baseline_median_ms: f64,
    pub pct_slower: f64,
    pub current_rss_delta_mb: f64,
    pub baseline_rss_delta_mb: f64,
    pub reason: String,
}

pub fn eval_audit_ms(
    id: &str,
    label: &str,
    rows: &[PerfSpan],
    span_name: &str,
    use_end_time: bool,
    pass_ms: f64,
    warn_ms: f64,
) -> Value {
    if let Some(r) = rows.iter().find(|r| r.span == span_name) {
        let val = if use_end_time {
            round2(r.t_ms + r.dur_ms)
        } else {
            r.dur_ms
        };
        let status = if val <= pass_ms {
            "pass"
        } else if val <= warn_ms {
            "warn"
        } else {
            "fail"
        };
        json!({
            "id": id,
            "label": label,
            "status": status,
            "value_ms": val,
            "budget_ms": pass_ms,
            "detail": r.detail,
        })
    } else {
        json!({
            "id": id,
            "label": label,
            "status": "na",
            "value_ms": Value::Null,
            "budget_ms": pass_ms,
            "detail": "Not recorded in latest trace",
        })
    }
}

pub fn score_audits(audits: &[Value]) -> (u32, &'static str) {
    let mut earned = 0.0f64;
    let mut possible = 0.0f64;
    for a in audits {
        match a.get("status").and_then(Value::as_str) {
            Some("pass") => {
                earned += 100.0;
                possible += 100.0;
            }
            Some("warn") => {
                earned += 65.0;
                possible += 100.0;
            }
            Some("fail") => {
                earned += 20.0;
                possible += 100.0;
            }
            _ => {}
        }
    }
    let score = if possible > 0.0 {
        (earned * 100.0 / possible).round().clamp(0.0, 100.0) as u32
    } else {
        100
    };
    let grade = match score {
        95..=100 => "A+",
        90..=94 => "A",
        80..=89 => "B",
        70..=79 => "C",
        60..=69 => "D",
        _ => "F",
    };
    (score, grade)
}

pub fn latest_session_rows(rows: &[PerfSpan], role: &str) -> (Option<String>, Vec<PerfSpan>) {
    let mut sessions: BTreeMap<String, (i64, usize)> = BTreeMap::new();
    for r in rows.iter().filter(|r| r.role == role) {
        let entry = sessions.entry(r.session_id.clone()).or_insert((r.ts, 0));
        entry.0 = entry.0.max(r.ts);
        entry.1 += 1;
    }
    if sessions.is_empty() {
        return (None, Vec::new());
    }
    let has_multi = sessions.values().any(|&(_, count)| count > 1);
    let best = sessions
        .into_iter()
        .filter(|(_, (_, count))| !has_multi || *count > 1)
        .max_by(|(sid_a, (ts_a, _)), (sid_b, (ts_b, _))| {
            ts_a.cmp(ts_b).then_with(|| sid_a.cmp(sid_b))
        });
    let Some((sid, _)) = best else {
        return (None, Vec::new());
    };
    let mut out: Vec<PerfSpan> = rows
        .iter()
        .filter(|r| r.session_id == sid)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.t_ms
            .partial_cmp(&b.t_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    (Some(sid), out)
}

fn median(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

pub fn detect_regressions(all_rows: &[PerfSpan], role: &str) -> Vec<RegressionAlert> {
    let mut by_session: BTreeMap<String, (i64, Vec<&PerfSpan>)> = BTreeMap::new();
    for r in all_rows.iter().filter(|r| r.role == role) {
        let entry = by_session
            .entry(r.session_id.clone())
            .or_insert_with(|| (r.ts, Vec::new()));
        entry.0 = entry.0.max(r.ts);
        entry.1.push(r);
    }
    let mut sessions: Vec<(String, i64, Vec<&PerfSpan>)> = by_session
        .into_iter()
        .map(|(sid, (ts, spans))| (sid, ts, spans))
        .collect();
    if sessions.len() < 2 {
        return Vec::new();
    }
    sessions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let current = &sessions[0].2;
    let baselines: Vec<&Vec<&PerfSpan>> = sessions.iter().skip(1).take(5).map(|s| &s.2).collect();

    let mut alerts = Vec::new();
    for cur in current {
        let mut base_durs = Vec::new();
        let mut base_rss_deltas = Vec::new();
        for b_spans in &baselines {
            if let Some(b) = b_spans.iter().find(|x| x.span == cur.span) {
                base_durs.push(b.dur_ms);
                base_rss_deltas.push(b.rss_delta_mb);
            }
        }
        if base_durs.is_empty() {
            continue;
        }
        let has_nonzero_rss_baseline = base_rss_deltas.iter().any(|&v| v != 0.0);
        let base_med_ms = round2(median(base_durs));
        let base_med_rss = round2(median(base_rss_deltas));
        let pct_slower = if base_med_ms > 0.0 {
            round2((cur.dur_ms - base_med_ms) * 100.0 / base_med_ms)
        } else {
            0.0
        };

        let slower = cur.dur_ms >= 20.0 && base_med_ms > 0.0 && cur.dur_ms > base_med_ms * 1.25;
        let heavier = has_nonzero_rss_baseline
            && cur.rss_delta_mb >= 25.0
            && cur.rss_delta_mb > base_med_rss + 25.0;

        if slower || heavier {
            let reason = match (slower, heavier) {
                (true, true) => format!(
                    "{:.1}ms vs {:.1}ms baseline (+{:.0}%) and +{:.1}MB RSS vs +{:.1}MB baseline",
                    cur.dur_ms, base_med_ms, pct_slower, cur.rss_delta_mb, base_med_rss
                ),
                (true, false) => format!(
                    "{:.1}ms vs {:.1}ms baseline (+{:.0}%)",
                    cur.dur_ms, base_med_ms, pct_slower
                ),
                (false, true) => format!(
                    "+{:.1}MB RSS delta vs +{:.1}MB baseline",
                    cur.rss_delta_mb, base_med_rss
                ),
                (false, false) => unreachable!(),
            };
            alerts.push(RegressionAlert {
                span: cur.span.clone(),
                role: role.to_string(),
                current_ms: cur.dur_ms,
                baseline_median_ms: base_med_ms,
                pct_slower,
                current_rss_delta_mb: cur.rss_delta_mb,
                baseline_rss_delta_mb: base_med_rss,
                reason,
            });
        }
    }
    alerts.sort_by(|a, b| {
        b.pct_slower
            .partial_cmp(&a.pct_slower)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    alerts
}

#[allow(clippy::too_many_arguments)]
pub fn build_lighthouse_report(
    app: &str,
    primary_role: &str,
    secondary_role: Option<&str>,
    specs: &[AuditSpec],
    extra_audits: Vec<Value>,
    all_rows: &[PerfSpan],
    live_extra: Map<String, Value>,
    bottleneck_threshold_ms: f64,
    ignore_bottlenecks: &[&str],
) -> Value {
    let os = sample_os_metrics();
    let (primary_sid, primary_rows) = latest_session_rows(all_rows, primary_role);
    let (secondary_sid, secondary_rows) = match secondary_role {
        Some(r) => latest_session_rows(all_rows, r),
        None => (None, Vec::new()),
    };

    let mut audits: Vec<Value> = specs
        .iter()
        .map(|s| {
            let rows = match s.role {
                AuditRole::Primary => &primary_rows,
                AuditRole::Secondary => &secondary_rows,
            };
            eval_audit_ms(
                s.id,
                s.label,
                rows,
                s.span_name,
                s.use_end_time,
                s.pass_ms,
                s.warn_ms,
            )
        })
        .collect();
    audits.extend(extra_audits);

    let (score, grade) = score_audits(&audits);

    let mut bottlenecks: Vec<&PerfSpan> = primary_rows
        .iter()
        .chain(secondary_rows.iter())
        .filter(|r| {
            r.dur_ms > bottleneck_threshold_ms && !ignore_bottlenecks.contains(&r.span.as_str())
        })
        .collect();
    bottlenecks.sort_by(|a, b| {
        b.dur_ms
            .partial_cmp(&a.dur_ms)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut regressions = detect_regressions(all_rows, primary_role);
    if let Some(sec) = secondary_role {
        regressions.extend(detect_regressions(all_rows, sec));
    }

    let mut by_sid: BTreeMap<String, (String, i64, f64, f64, usize)> = BTreeMap::new();
    for r in all_rows {
        let entry = by_sid
            .entry(r.session_id.clone())
            .or_insert_with(|| (r.role.clone(), r.ts, 0.0, 0.0, 0));
        entry.1 = entry.1.max(r.ts);
        entry.2 = entry.2.max(r.t_ms + r.dur_ms);
        entry.3 = entry.3.max(r.rss_mb);
        entry.4 += 1;
    }
    const MAX_HISTORY: usize = 15;
    struct HistoryEntry {
        ts: i64,
        sid: String,
        role: String,
        max_ms: f64,
        peak_rss: f64,
        count: usize,
    }
    impl PartialEq for HistoryEntry {
        fn eq(&self, other: &Self) -> bool {
            self.ts == other.ts && self.sid == other.sid
        }
    }
    impl Eq for HistoryEntry {}
    impl Ord for HistoryEntry {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            // Max-heap keeps the *worst* entry on top: oldest `ts`, then largest `sid`.
            other
                .ts
                .cmp(&self.ts)
                .then_with(|| self.sid.cmp(&other.sid))
        }
    }
    impl PartialOrd for HistoryEntry {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }

    let mut top_history: BinaryHeap<HistoryEntry> = BinaryHeap::with_capacity(MAX_HISTORY + 1);
    for (sid, (r, ts, max_ms, peak_rss, count)) in by_sid {
        let entry = HistoryEntry {
            ts,
            sid,
            role: r,
            max_ms,
            peak_rss,
            count,
        };
        if top_history.len() < MAX_HISTORY {
            top_history.push(entry);
        } else if let Some(worst) = top_history.peek() {
            if entry.cmp(worst) == std::cmp::Ordering::Less {
                top_history.pop();
                top_history.push(entry);
            }
        }
    }
    let history: Vec<Value> = top_history
        .into_sorted_vec()
        .into_iter()
        .map(|h| {
            json!({
                "session_id": h.sid,
                "role": h.role,
                "ts": h.ts,
                "total_ms": round2(h.max_ms),
                "peak_rss_mb": round2(h.peak_rss),
                "spans": h.count,
            })
        })
        .collect();

    let mut live_map = Map::new();
    live_map.insert("role".into(), json!(current_role()));
    live_map.insert("session_id".into(), json!(current_session_id()));
    live_map.insert("uptime_s".into(), json!(round2(elapsed_ms() / 1000.0)));
    live_map.insert("rss_mb".into(), json!(os.rss_mb));
    live_map.insert("peak_rss_mb".into(), json!(os.peak_rss_mb));
    live_map.insert("private_mb".into(), json!(os.private_mb));
    live_map.insert("cpu_user_ms".into(), json!(os.cpu_user_ms));
    live_map.insert("cpu_kernel_ms".into(), json!(os.cpu_kernel_ms));
    live_map.insert("cpu_total_ms".into(), json!(round2(os.total_cpu_ms())));
    live_map.insert("cycles".into(), json!(os.cycles));
    for (k, v) in live_extra {
        live_map.insert(k, v);
    }

    json!({
        "app": app,
        "score": score,
        "grade": grade,
        "live": Value::Object(live_map),
        "audits": audits,
        "bottlenecks": bottlenecks.into_iter().take(12).collect::<Vec<_>>(),
        "regressions": regressions,
        "primary_session": {
            "role": primary_role,
            "session_id": primary_sid,
            "spans": primary_rows,
        },
        "secondary_session": {
            "role": secondary_role,
            "session_id": secondary_sid,
            "spans": secondary_rows,
        },
        "history": history,
    })
}
