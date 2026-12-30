//! Chrome Trace / Perfetto JSON exporter (`https://ui.perfetto.dev`).

use std::fmt::Write as _;

use crate::span::PerfSpan;

fn pid_for_role(role: &str) -> u64 {
    match role {
        "service" | "daemon" => 1,
        "desktop" | "ui" | "screenshot" => 2,
        _ => 3,
    }
}

/// Append a JSON-quoted, properly escaped string directly into `out`.
pub(crate) fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0c => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x00..=0x1f => {
                if start < i {
                    out.push_str(&s[start..i]);
                }
                let _ = write!(out, "\\u{b:04x}");
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.push_str(&s[start..i]);
        }
        out.push_str(esc);
        start = i + 1;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

/// Append a JSON number for `f64`, emitting `null` for non-finite values and matching
/// `serde_json` decimal formatting (`10.0` instead of `10`).
pub(crate) fn write_json_f64(out: &mut String, v: f64) {
    if !v.is_finite() {
        out.push_str("null");
        return;
    }
    let start = out.len();
    let _ = write!(out, "{v}");
    if !out[start..]
        .bytes()
        .any(|b| matches!(b, b'.' | b'e' | b'E'))
    {
        out.push_str(".0");
    }
}

fn write_span_args(out: &mut String, s: &PerfSpan) {
    out.push_str(r#"{"cpu_ms":"#);
    write_json_f64(out, s.cpu_ms);
    out.push_str(r#","cycles":"#);
    let _ = write!(out, "{}", s.cycles);
    out.push_str(r#","detail":"#);
    write_json_str(out, &s.detail);
    out.push_str(r#","rss_delta_mb":"#);
    write_json_f64(out, s.rss_delta_mb);
    out.push_str(r#","rss_mb":"#);
    write_json_f64(out, s.rss_mb);
    out.push_str(r#","session_id":"#);
    write_json_str(out, &s.session_id);
    out.push('}');
}

pub fn export_perfetto_json(spans: &[PerfSpan]) -> String {
    let mut out = String::with_capacity(64 + spans.len() * 384);
    let mut seen_roles: Vec<(u64, &str)> = Vec::with_capacity(4);
    let mut first = true;

    out.push_str(r#"{"displayTimeUnit":"ms","traceEvents":["#);

    for s in spans {
        let pid = pid_for_role(&s.role);
        let tid = if s.tid == 0 { 1 } else { s.tid & 0xFFFF_FFFF };

        if !seen_roles.contains(&(pid, s.role.as_str())) {
            seen_roles.push((pid, s.role.as_str()));
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(r#"{"args":{"name":"#);
            write_json_str(&mut out, &s.role);
            out.push_str(r#"},"name":"process_name","ph":"M","pid":"#);
            let _ = write!(out, "{pid}");
            out.push_str(r#","tid":0}"#);
        }

        let ts_us = (s.t_ms.max(0.0) * 1000.0) as u64;
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(r#"{"args":"#);
        write_span_args(&mut out, s);
        out.push_str(r#","cat":"#);
        write_json_str(&mut out, &s.role);
        let is_complete = s.dur_ms > 0.0;
        if is_complete {
            let dur_us = (s.dur_ms * 1000.0).max(1.0) as u64;
            out.push_str(r#","dur":"#);
            let _ = write!(out, "{dur_us}");
            out.push_str(r#","name":"#);
            write_json_str(&mut out, &s.span);
            out.push_str(r#","ph":"X","pid":"#);
        } else {
            out.push_str(r#","name":"#);
            write_json_str(&mut out, &s.span);
            out.push_str(r#","ph":"i","pid":"#);
        }
        let _ = write!(out, "{pid}");
        if !is_complete {
            out.push_str(r#","s":"p""#);
        }
        out.push_str(r#","tid":"#);
        let _ = write!(out, "{tid}");
        out.push_str(r#","ts":"#);
        let _ = write!(out, "{ts_us}");
        out.push('}');

        let end_ts_us = ts_us + (s.dur_ms.max(0.0) * 1000.0) as u64;
        out.push_str(r#",{"args":{"rss_mb":"#);
        write_json_f64(&mut out, s.rss_mb);
        out.push_str(r#"},"name":"RSS (MB)","ph":"C","pid":"#);
        let _ = write!(out, "{pid}");
        out.push_str(r#","ts":"#);
        let _ = write!(out, "{end_ts_us}");
        out.push_str(r#"},{"args":{"cpu_ms":"#);
        write_json_f64(&mut out, s.cpu_ms);
        out.push_str(r#"},"name":"CPU (ms)","ph":"C","pid":"#);
        let _ = write!(out, "{pid}");
        out.push_str(r#","ts":"#);
        let _ = write!(out, "{end_ts_us}");
        out.push('}');
    }

    out.push_str("]}");
    out
}
