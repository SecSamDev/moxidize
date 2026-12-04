use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};

use moxidize_core::{
    action::metrics::{StartMetricsForProcess, StartMetricsForService},
    err::MoxidizeResult,
    parameters::TestParameters,
};

use super::{run_metrics_loop, CpuBaseline, MetricsReader, SampleResult};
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
        LinuxServiceReader::new(service_name),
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
        LinuxProcessReader::new(pid),
    );
    Ok(())
}

struct LinuxServiceReader {
    service_name: String,
    cpu: CpuBaseline,
    prev_instant: std::time::Instant,
}

impl LinuxServiceReader {
    fn new(service_name: String) -> Self {
        Self {
            service_name,
            cpu: CpuBaseline::default(),
            prev_instant: std::time::Instant::now(),
        }
    }
}

impl MetricsReader for LinuxServiceReader {
    fn read(&mut self) -> SampleResult {
        let pid = match get_service_process_id(&self.service_name).ok() {
            Some(p) => p,
            None => return SampleResult::Stop,
        };
        sample(pid, &mut self.cpu, &mut self.prev_instant)
    }
}

struct LinuxProcessReader {
    pid: u32,
    cpu: CpuBaseline,
    prev_instant: std::time::Instant,
}

impl LinuxProcessReader {
    fn new(pid: u32) -> Self {
        Self {
            pid,
            cpu: CpuBaseline::default(),
            prev_instant: std::time::Instant::now(),
        }
    }
}

impl MetricsReader for LinuxProcessReader {
    fn read(&mut self) -> SampleResult {
        sample(self.pid, &mut self.cpu, &mut self.prev_instant)
    }
}

/// One memory and CPU reading of `pid`. The first reading only sets the CPU baseline.
fn sample(pid: u32, cpu: &mut CpuBaseline, prev_instant: &mut std::time::Instant) -> SampleResult {
    let now = std::time::Instant::now();
    let elapsed = now.duration_since(*prev_instant).as_secs_f32();
    *prev_instant = now;
    let Some(ram) = read_proc_memory(pid) else {
        log::warn!("Failed to read memory for pid {pid}, skipping sample");
        return SampleResult::Skip;
    };
    let Some(ticks) = read_proc_cpu_ticks(pid) else {
        return SampleResult::Skip;
    };
    match cpu.fraction(pid, ticks, elapsed, clk_tck() as f32) {
        Some(fraction) => SampleResult::Ok(ram, fraction),
        None => SampleResult::Skip,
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

/// Total CPU time (user + system) of `pid` in clock ticks, from /proc/<pid>/stat.
fn read_proc_cpu_ticks(pid: u32) -> Option<u64> {
    let content = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    // Use rfind(')') to correctly handle process names that contain spaces.
    let after_comm = &content[content.rfind(')')? + 1..];
    // Fields after ')': state(0) ppid(1) pgrp(2) session(3) tty(4) tpgid(5) flags(6)
    //   minflt(7) cminflt(8) majflt(9) cmajflt(10) utime(11) stime(12)
    let mut it = after_comm.split_whitespace();
    let utime: u64 = it.nth(11)?.parse().ok()?;
    let stime: u64 = it.next()?.parse().ok()?;
    Some(utime + stime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_discard_first_cpu_sample_without_baseline() {
        // This process has used some CPU already; measured against a baseline of
        // zero ticks that would read as a spike.
        let mut busy = 0u64;
        for i in 0..20_000_000u64 {
            busy = busy.wrapping_add(i);
        }
        assert_ne!(busy, 1);
        let mut reader = LinuxProcessReader::new(std::process::id());
        assert!(
            matches!(reader.read(), SampleResult::Skip),
            "the first reading only sets the baseline"
        );
        assert!(matches!(reader.read(), SampleResult::Ok(_, _)));
    }

    #[test]
    fn should_start_a_new_baseline_when_a_service_restarts_under_another_pid() {
        let mut cpu = CpuBaseline::default();
        assert_eq!(cpu.fraction(1, 5_000, 1.0, 100.0), None);
        let busy = cpu.fraction(1, 5_100, 1.0, 100.0).unwrap();
        assert!((busy - 1.0).abs() < 1e-6, "{busy}");
        // New pid with far fewer ticks than the old one: no negative or huge sample.
        assert_eq!(cpu.fraction(2, 10, 1.0, 100.0), None);
        assert!(cpu.fraction(2, 60, 1.0, 100.0).unwrap() > 0.4);
    }
}
