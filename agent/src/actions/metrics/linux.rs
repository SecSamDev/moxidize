use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};

use moxidize_core::{
    action::metrics::{StartMetricsForProcess, StartMetricsForService},
    err::MoxidizeResult,
    parameters::TestParameters,
};

use super::{run_metrics_loop, MetricsReader, SampleResult};
use crate::{
    actions::service::get_service_process_id, common::MetricCalculator, state::AgentState,
};

pub fn start_metric_for_service(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let parameters: StartMetricsForService = parameters.try_into()?;
    let stopper = Arc::new(AtomicBool::new(true));
    let service_name = parameters.service_name.clone();
    let calc = Arc::new(Mutex::new(MetricCalculator::new()));

    let is_new = !state.service_metrics.contains_key(&service_name);
    let total = state.service_metrics.len() + state.process_metrics.len();
    if is_new && total >= crate::state::MAX_METRIC_THREADS {
        return Err(moxidize_core::err::MoxidizeError::Other(format!(
            "Metrics thread limit ({}) reached: cannot start metrics for service {}",
            crate::state::MAX_METRIC_THREADS,
            service_name
        )));
    }

    if let Some((old, _)) = state.service_metrics.get(&service_name) {
        old.store(false, Ordering::Relaxed);
    }
    state
        .service_metrics
        .insert(service_name.clone(), (stopper.clone(), calc.clone()));

    log::debug!(
        "Metrics: starting sampling thread for service '{}' ({} active)",
        service_name,
        state.service_metrics.len()
    );
    run_metrics_loop(
        stopper,
        calc,
        parameters.sampling_frequency,
        LinuxServiceReader {
            service_name,
            prev_ticks: 0,
            prev_instant: std::time::Instant::now(),
        },
    );
    Ok(())
}

pub fn start_metric_for_process(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let params: StartMetricsForProcess = parameters.try_into()?;
    let pid = params.pid;
    let stopper = Arc::new(AtomicBool::new(true));
    let calc = Arc::new(Mutex::new(MetricCalculator::new()));

    let is_new = !state.process_metrics.contains_key(&pid);
    let total = state.service_metrics.len() + state.process_metrics.len();
    if is_new && total >= crate::state::MAX_METRIC_THREADS {
        return Err(moxidize_core::err::MoxidizeError::Other(format!(
            "Metrics thread limit ({}) reached: cannot start metrics for PID {}",
            crate::state::MAX_METRIC_THREADS,
            pid
        )));
    }

    if let Some((old, _)) = state.process_metrics.get(&pid) {
        old.store(false, Ordering::Relaxed);
    }
    state
        .process_metrics
        .insert(pid, (stopper.clone(), calc.clone()));

    log::debug!(
        "Metrics: starting sampling thread for PID {} ({} active)",
        pid,
        state.process_metrics.len()
    );
    run_metrics_loop(
        stopper,
        calc,
        params.sampling_frequency,
        LinuxProcessReader {
            pid,
            prev_ticks: 0,
            prev_instant: std::time::Instant::now(),
        },
    );
    Ok(())
}

struct LinuxServiceReader {
    service_name: String,
    prev_ticks: u64,
    prev_instant: std::time::Instant,
}

impl MetricsReader for LinuxServiceReader {
    fn read(&mut self) -> SampleResult {
        let pid = match get_service_process_id(&self.service_name).ok() {
            Some(p) => p,
            None => return SampleResult::Stop,
        };
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.prev_instant).as_secs_f32();
        self.prev_instant = now;
        let ram = match read_proc_memory(pid) {
            Some(r) => r,
            None => {
                log::warn!("Failed to read memory for pid {pid}, skipping sample");
                return SampleResult::Skip;
            }
        };
        let (cpu, ticks) = read_proc_cpu(pid, self.prev_ticks, elapsed);
        self.prev_ticks = ticks;
        SampleResult::Ok(ram, cpu)
    }
}

struct LinuxProcessReader {
    pid: u32,
    prev_ticks: u64,
    prev_instant: std::time::Instant,
}

impl MetricsReader for LinuxProcessReader {
    fn read(&mut self) -> SampleResult {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.prev_instant).as_secs_f32();
        self.prev_instant = now;
        let ram = match read_proc_memory(self.pid) {
            Some(r) => r,
            None => {
                log::warn!(
                    "Failed to read memory for pid {}, skipping sample",
                    self.pid
                );
                return SampleResult::Skip;
            }
        };
        let (cpu, ticks) = read_proc_cpu(self.pid, self.prev_ticks, elapsed);
        self.prev_ticks = ticks;
        SampleResult::Ok(ram, cpu)
    }
}

/// Returns the kernel's clock tick frequency (CONFIG_HZ) via sysconf.
/// Cached on first call; falls back to 100 if sysconf fails.
fn clk_tck() -> u64 {
    static CLK_TCK: OnceLock<u64> = OnceLock::new();
    *CLK_TCK.get_or_init(|| {
        // SAFETY: sysconf is always safe to call with a valid name constant.
        let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if v > 0 {
            v as u64
        } else {
            100
        }
    })
}

/// Reads RSS memory in bytes from /proc/<pid>/status.
fn read_proc_memory(pid: u32) -> Option<u64> {
    let content = std::fs::read_to_string(format!("/proc/{}/status", pid)).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

/// Returns (cpu_fraction_per_core, new_total_ticks) from /proc/<pid>/stat.
/// cpu_fraction is in [0.0, 1.0+] per core over the elapsed wall-clock interval.
fn read_proc_cpu(pid: u32, prev_ticks: u64, elapsed_secs: f32) -> (f32, u64) {
    let content = match std::fs::read_to_string(format!("/proc/{}/stat", pid)) {
        Ok(v) => v,
        Err(_) => return (0.0, prev_ticks),
    };

    // Use rfind(')') to correctly handle process names that contain spaces.
    let after_comm = match content.rfind(')') {
        Some(pos) => &content[pos + 1..],
        None => return (0.0, prev_ticks),
    };

    // Fields after ')': state(0) ppid(1) pgrp(2) session(3) tty(4) tpgid(5) flags(6)
    //   minflt(7) cminflt(8) majflt(9) cmajflt(10) utime(11) stime(12)
    let mut it = after_comm.split_whitespace();
    let utime: u64 = it.nth(11).and_then(|s| s.parse().ok()).unwrap_or(0);
    let stime: u64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let total = utime + stime;

    let clk_tck = clk_tck();
    let delta = total.saturating_sub(prev_ticks);
    let cpu = if elapsed_secs > 0.0 {
        delta as f32 / (clk_tck as f32 * elapsed_secs)
    } else {
        0.0
    };

    (cpu, total)
}
