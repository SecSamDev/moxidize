use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use windows::Win32::{
    Foundation::{CloseHandle, FILETIME},
    System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        SystemInformation::GetSystemTimeAsFileTime,
        Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_INFORMATION},
    },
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
        WindowsServiceReader {
            service_name,
            last_wall: unsafe { GetSystemTimeAsFileTime() },
            last_kernel: FILETIME::default(),
            last_user: FILETIME::default(),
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
        WindowsProcessReader {
            pid,
            last_wall: unsafe { GetSystemTimeAsFileTime() },
            last_kernel: FILETIME::default(),
            last_user: FILETIME::default(),
        },
    );
    Ok(())
}

struct WindowsServiceReader {
    service_name: String,
    last_wall: FILETIME,
    last_kernel: FILETIME,
    last_user: FILETIME,
}

impl MetricsReader for WindowsServiceReader {
    fn read(&mut self) -> SampleResult {
        let pid = match get_service_process_id(&self.service_name).ok() {
            Some(p) => p,
            None => return SampleResult::Stop,
        };
        let (ram, cpu, lw, lk, lu) =
            get_cpu_and_memory_usage(pid, self.last_wall, self.last_kernel, self.last_user);
        self.last_wall = lw;
        self.last_kernel = lk;
        self.last_user = lu;
        SampleResult::Ok(ram, cpu)
    }
}

struct WindowsProcessReader {
    pid: u32,
    last_wall: FILETIME,
    last_kernel: FILETIME,
    last_user: FILETIME,
}

impl MetricsReader for WindowsProcessReader {
    fn read(&mut self) -> SampleResult {
        let (ram, cpu, lw, lk, lu) =
            get_cpu_and_memory_usage(self.pid, self.last_wall, self.last_kernel, self.last_user);
        self.last_wall = lw;
        self.last_kernel = lk;
        self.last_user = lu;
        SampleResult::Ok(ram, cpu)
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// Returns (ram_bytes, cpu_fraction_per_core, wall_time, kernel_time, user_time).
/// cpu_fraction is delta process time / delta wall time in [0.0, 1.0+] per core.
/// Times are passed back so the caller can use them as the baseline for the next sample.
fn get_cpu_and_memory_usage(
    pid: u32,
    last_wall: FILETIME,
    last_kernel: FILETIME,
    last_user: FILETIME,
) -> (u64, f32, FILETIME, FILETIME, FILETIME) {
    let process = match unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) } {
        Ok(h) => h,
        Err(_) => return (0, 0.0, last_wall, last_kernel, last_user),
    };

    // RAM: working set size of the process.
    let mut process_memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let pmp = std::ptr::addr_of_mut!(process_memory);
    let ram_used = if unsafe {
        GetProcessMemoryInfo(
            process,
            pmp as _,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
    }
    .is_ok()
    {
        process_memory.WorkingSetSize as u64
    } else {
        0
    };

    // CPU: (delta kernel + delta user) / delta wall time, all in 100-ns units.
    let wall_time = unsafe { GetSystemTimeAsFileTime() };
    let mut creation_time = FILETIME::default();
    let mut exit_time = FILETIME::default();
    let mut kernel_time = FILETIME::default();
    let mut user_time = FILETIME::default();
    let cpu = if unsafe {
        GetProcessTimes(
            process,
            &mut creation_time,
            &mut exit_time,
            &mut kernel_time,
            &mut user_time,
        )
    }
    .is_ok()
    {
        let delta_wall = filetime_to_u64(wall_time).saturating_sub(filetime_to_u64(last_wall));
        let delta_process = filetime_to_u64(kernel_time)
            .saturating_sub(filetime_to_u64(last_kernel))
            + filetime_to_u64(user_time).saturating_sub(filetime_to_u64(last_user));
        if delta_wall > 0 {
            delta_process as f32 / delta_wall as f32
        } else {
            0.0
        }
    } else {
        0.0
    };

    unsafe {
        let _ = CloseHandle(process);
    }

    (ram_used, cpu, wall_time, kernel_time, user_time)
}
