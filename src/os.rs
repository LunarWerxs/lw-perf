//! OS process metrics (RSS, peak RSS, private commit, CPU time, hardware CPU cycles).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct OsMetrics {
    pub rss_mb: f64,
    pub peak_rss_mb: f64,
    pub private_mb: f64,
    pub cpu_user_ms: f64,
    pub cpu_kernel_ms: f64,
    pub cycles: u64,
}

impl OsMetrics {
    pub fn total_cpu_ms(self) -> f64 {
        self.cpu_user_ms + self.cpu_kernel_ms
    }
}

pub(crate) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(windows)]
pub fn sample_os_metrics() -> OsMetrics {
    use core::ffi::c_void;

    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn to_ms(self) -> f64 {
            let ticks = ((self.high as u64) << 32) | (self.low as u64);
            ticks as f64 / 10_000.0
        }
    }

    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
        fn GetProcessTimes(
            h_process: *mut c_void,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn QueryProcessCycleTime(process: *mut c_void, cycle_time: *mut u64) -> i32;
    }

    let mut out = OsMetrics::default();
    const MB: f64 = 1024.0 * 1024.0;
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the calling process;
    // `pmc.cb` is set to `size_of::<ProcessMemoryCountersEx>()`, and all out-pointers
    // reference valid, aligned stack locals.
    unsafe {
        let h = GetCurrentProcess();
        let mut pmc = core::mem::zeroed::<ProcessMemoryCountersEx>();
        pmc.cb = core::mem::size_of::<ProcessMemoryCountersEx>() as u32;
        if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 {
            out.rss_mb = round2(pmc.working_set_size as f64 / MB);
            out.peak_rss_mb = round2(pmc.peak_working_set_size as f64 / MB);
            out.private_mb = round2(pmc.private_usage as f64 / MB);
        }
        let (mut ct, mut et, mut kt, mut ut) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        if GetProcessTimes(h, &mut ct, &mut et, &mut kt, &mut ut) != 0 {
            out.cpu_kernel_ms = round2(kt.to_ms());
            out.cpu_user_ms = round2(ut.to_ms());
        }
        let mut cycles = 0u64;
        if QueryProcessCycleTime(h, &mut cycles) != 0 {
            out.cycles = cycles;
        }
    }
    out
}

#[cfg(target_os = "linux")]
pub fn sample_os_metrics() -> OsMetrics {
    let mut out = OsMetrics::default();
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(val) = parse_kb_line(line, "VmRSS:") {
                out.rss_mb = round2(val / 1024.0);
            } else if let Some(val) = parse_kb_line(line, "VmHWM:") {
                out.peak_rss_mb = round2(val / 1024.0);
            } else if let Some(val) = parse_kb_line(line, "RssAnon:") {
                out.private_mb = round2(val / 1024.0);
            }
        }
    }
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
        if let Some(end_paren) = stat.rfind(')') {
            let fields: Vec<&str> = stat[end_paren + 1..].split_whitespace().collect();
            // After comm (index 0 in full stat is pid, 1 is comm), state is fields[0].
            // utime is field #14 (1-based) => fields[11], stime is #15 => fields[12].
            if fields.len() > 12 {
                let ticks_per_sec = 100.0f64;
                if let Ok(utime) = fields[11].parse::<u64>() {
                    out.cpu_user_ms = round2((utime as f64 / ticks_per_sec) * 1000.0);
                }
                if let Ok(stime) = fields[12].parse::<u64>() {
                    out.cpu_kernel_ms = round2((stime as f64 / ticks_per_sec) * 1000.0);
                }
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn parse_kb_line(line: &str, prefix: &str) -> Option<f64> {
    let rest = line.strip_prefix(prefix)?.trim();
    let num = rest.split_whitespace().next()?;
    num.parse::<f64>().ok()
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn sample_os_metrics() -> OsMetrics {
    OsMetrics::default()
}
