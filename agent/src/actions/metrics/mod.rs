pub mod shared;

#[cfg(target_os = "windows")]
mod win;
#[cfg(target_os = "windows")]
pub use win::{start_metric_for_process, start_metric_for_service};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{start_metric_for_process, start_metric_for_service};

pub use shared::{stop_metric_for_process, stop_metric_for_service};

use crate::common::MetricCalculator;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

/// Result of one metrics sample. Returned by `MetricsReader::read`.
pub(super) enum SampleResult {
    /// Record this (ram_bytes, cpu_fraction) sample.
    Ok(u64, f32),
    /// Skip this interval (e.g. memory read failed) but keep the loop running.
    Skip,
    /// Exit the sampling thread (e.g. the monitored process/service disappeared).
    Stop,
}

/// Platform-specific CPU/RAM reader. Implementations carry their own state
/// (previous tick counts, FILETIMEs, etc.) and are consumed by `run_metrics_loop`.
pub(super) trait MetricsReader: Send + 'static {
    fn read(&mut self) -> SampleResult;
}

/// Turns a process's running total of CPU time into a fraction of one core per interval.
/// A total is only meaningful against an earlier one: the first reading (and the first
/// after the monitored pid changes or the counter goes backwards) sets the baseline and
/// yields no sample, instead of dividing the process's whole lifetime by one interval.
#[derive(Default)]
pub(super) struct CpuBaseline {
    last: Option<(u32, u64)>,
}

impl CpuBaseline {
    /// `total` is the cumulative CPU time of process `pid` in units of `per_second`.
    pub(super) fn fraction(
        &mut self,
        pid: u32,
        total: u64,
        elapsed_secs: f32,
        per_second: f32,
    ) -> Option<f32> {
        let previous = self.last.replace((pid, total));
        let (previous_pid, previous_total) = previous?;
        if previous_pid != pid || total < previous_total {
            return None;
        }
        if elapsed_secs <= 0.0 {
            return Some(0.0);
        }
        Some((total - previous_total) as f32 / (per_second * elapsed_secs))
    }
}

/// Spawns a background sampling thread that reads metrics via `reader` and records
/// them into `calc` until `stopper` is set to `false`.
pub(super) fn run_metrics_loop<R: MetricsReader>(
    stopper: Arc<AtomicBool>,
    calc: Arc<Mutex<MetricCalculator>>,
    sampling_frequency: Duration,
    mut reader: R,
) {
    std::thread::spawn(move || {
        loop {
            if !stopper.load(Ordering::Relaxed) {
                break;
            }
            match reader.read() {
                SampleResult::Ok(ram, cpu) => {
                    calc.lock().unwrap_or_else(|e| e.into_inner()).add(ram, cpu);
                }
                SampleResult::Skip => {}
                SampleResult::Stop => return,
            }
            // Sleep in small steps so the stopper is checked promptly on shutdown.
            let mut remaining = sampling_frequency;
            while remaining > Duration::ZERO && stopper.load(Ordering::Relaxed) {
                let step = remaining.min(Duration::from_millis(100));
                std::thread::sleep(step);
                remaining = remaining.saturating_sub(step);
            }
        }
    });
}
