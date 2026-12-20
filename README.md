# lw-perf

Lightweight Lighthouse-style startup and runtime span profiler for Rust apps.

## Features
- **OS metrics (`os`)**: RSS, peak RSS, private commit, CPU time (user/kernel), and hardware CPU cycles on Windows (`kernel32.dll`) and safe `/proc/self` parsing on Linux (zero-cost fallback elsewhere / `wasm32`).
- **Span tracing (`span`)**: RAII `SpanGuard` recording wall time (`dur_ms`), `rss_delta_mb`, `cpu_ms`, `cycles`, and thread id (`tid`).
- **Lighthouse audits (`report`)**: Configurable pass/warn/fail budgets, 0–100 score, `A+`..`F` grade, and history summary.
- **Regression detection (`report::detect_regressions`)**: Compares the latest session against the median of up to 5 prior sessions and flags slower spans or larger RSS jumps.
- **Perfetto export (`perfetto`)**: Emits Chrome Trace / Perfetto JSON (`ui.perfetto.dev`) with duration spans, instant markers, and RSS/CPU counters.
- **Optional SQLite storage (`--features sqlite`)**: Single-file `SqlitePerfStore` (`journal_mode = DELETE`) that auto-prunes to the latest 25 sessions.
- **Optional Tracy hook (`--features tracy`)**: Emits Tracy zones when enabled; zero overhead when disabled.

## Usage
```toml
[dependencies]
lw-perf = { git = "https://github.com/LunarWerxs/lw-perf", rev = "<SHA>", version = "0.1.0", features = ["sqlite"] }
```

```rust
lw_perf::init("desktop");
let sp = lw_perf::span("startup");
// ... work ...
sp.finish("ok");

if let Ok(store) = lw_perf::SqlitePerfStore::open(path) {
    let _ = lw_perf::flush_to_storage(&store);
}
```

## CLI Convention
Apps using `lw-perf` expose:
- `--lighthouse` — prints the Lighthouse JSON report (score, grade, audits, bottlenecks, regressions, history).
- `--perfetto <path>` — writes a Perfetto JSON trace file ready for `https://ui.perfetto.dev`.
