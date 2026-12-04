use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME},
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION},
    },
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
        WindowsServiceReader {
            service_name,
            cpu: CpuBaseline::default(),
            prev_instant: Instant::now(),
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
    if pid == 0 {
        // PID 0 is the idle pseudo-process: it cannot be opened, so it would only ever
        // produce empty samples.
        return Err(moxidize_core::err::MoxidizeError::InvalidInput(
            "StartMetricsForProcess: pid 0 cannot be monitored".into(),
        ));
    }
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
        WindowsProcessReader {
            pid,
            cpu: CpuBaseline::default(),
            prev_instant: Instant::now(),
        },
    );
    Ok(())
}

struct WindowsServiceReader {
    service_name: String,
    cpu: CpuBaseline,
    prev_instant: Instant,
}

impl MetricsReader for WindowsServiceReader {
    fn read(&mut self) -> SampleResult {
        let pid = match get_service_process_id(&self.service_name).ok() {
            Some(p) => p,
            None => return SampleResult::Stop,
        };
        match sample(pid, &mut self.cpu, &mut self.prev_instant) {
            // The service may be between two processes (a restart): wait for the next one.
            SampleResult::Stop => SampleResult::Skip,
            other => other,
        }
    }
}

struct WindowsProcessReader {
    pid: u32,
    cpu: CpuBaseline,
    prev_instant: Instant,
}

impl MetricsReader for WindowsProcessReader {
    fn read(&mut self) -> SampleResult {
        sample(self.pid, &mut self.cpu, &mut self.prev_instant)
    }
}

/// CPU time is counted in 100-ns units.
const CPU_UNITS_PER_SECOND: f32 = 10_000_000.0;

fn sample(pid: u32, cpu: &mut CpuBaseline, prev_instant: &mut Instant) -> SampleResult {
    let now = Instant::now();
    let elapsed = now.duration_since(*prev_instant).as_secs_f32();
    *prev_instant = now;
    match read_process(pid) {
        // The process is gone: nothing more to measure, and no zero sample to skew the
        // averages (the Linux reader stops the same way).
        Reading::Gone => SampleResult::Stop,
        Reading::Unreadable => SampleResult::Skip,
        Reading::Usage { ram, cpu_time } => {
            match cpu.fraction(pid, cpu_time, elapsed, CPU_UNITS_PER_SECOND) {
                Some(fraction) => SampleResult::Ok(ram, fraction),
                None => SampleResult::Skip,
            }
        }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

enum Reading {
    /// The process cannot be opened any more.
    Gone,
    /// The process is there but its counters could not be read this time.
    Unreadable,
    /// Working set in bytes and kernel + user time in 100-ns units.
    Usage { ram: u64, cpu_time: u64 },
}

fn read_process(pid: u32) -> Reading {
    let process = match unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return Reading::Gone,
    };

    let mut process_memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let pmp = std::ptr::addr_of_mut!(process_memory);
    let memory_read = unsafe {
        GetProcessMemoryInfo(
            process,
            pmp as _,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    }
    .is_ok();

    let mut creation_time = FILETIME::default();
    let mut exit_time = FILETIME::default();
    let mut kernel_time = FILETIME::default();
    let mut user_time = FILETIME::default();
    let times_read = unsafe {
        GetProcessTimes(
            process,
            &mut creation_time,
            &mut exit_time,
            &mut kernel_time,
            &mut user_time,
        )
    }
    .is_ok();

    unsafe {
        let _ = CloseHandle(process);
    }

    if !memory_read || !times_read {
        return Reading::Unreadable;
    }
    Reading::Usage {
        ram: process_memory.WorkingSetSize as u64,
        cpu_time: filetime_to_u64(kernel_time) + filetime_to_u64(user_time),
    }
}
