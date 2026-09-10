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
