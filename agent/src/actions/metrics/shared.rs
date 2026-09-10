use moxidize_core::{
    action::metrics::StopMetricsForService,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::state::AgentState;

pub fn stop_metric_for_service(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let params: StopMetricsForService = parameters.try_into()?;
    let result = {
        if let Some((stopper, calc)) = state.service_metrics.remove(&params.service_name) {
            stopper.store(false, std::sync::atomic::Ordering::Relaxed);
            Some(calc)
        } else {
            None
        }
    };
    if let Some(calc) = result {
        let calc = calc.lock().unwrap_or_else(|e| e.into_inner());
        if calc.samples > 0 {
            let (avg_ram, avg_cpu) = calc.calculate();
            if params.max_average_cpu > 0.0 && avg_cpu > params.max_average_cpu {
                return Err(MoxidizeError::Other(format!(
                    "Service '{}' average CPU {:.2} exceeded limit {:.2}",
                    params.service_name, avg_cpu, params.max_average_cpu
                )));
            }
            if params.max_average_ram > 0 && avg_ram > params.max_average_ram {
                return Err(MoxidizeError::Other(format!(
                    "Service '{}' average RAM {} bytes exceeded limit {} bytes",
                    params.service_name, avg_ram, params.max_average_ram
                )));
            }
            if params.max_p95_cpu > 0.0 {
                let p95 = calc.percentile_cpu(0.95);
                if p95 > params.max_p95_cpu {
                    return Err(MoxidizeError::Other(format!(
                        "Service '{}' p95 CPU {:.2} exceeded limit {:.2}",
                        params.service_name, p95, params.max_p95_cpu
                    )));
                }
            }
            if params.max_p95_ram > 0 {
                let p95 = calc.percentile_ram(0.95);
                if p95 > params.max_p95_ram {
                    return Err(MoxidizeError::Other(format!(
                        "Service '{}' p95 RAM {} bytes exceeded limit {} bytes",
                        params.service_name, p95, params.max_p95_ram
                    )));
                }
            }
            if params.spike_threshold > 0.0 {
                let spikes = calc.cpu_spike_count(params.spike_threshold);
                if spikes > params.max_spike_count as usize {
                    return Err(MoxidizeError::Other(format!(
                        "Service '{}' had {} CPU spikes above {:.2} (limit {})",
                        params.service_name, spikes, params.spike_threshold, params.max_spike_count
                    )));
                }
            }
        }
    } else {
        log::warn!(
            "StopMetricsForService: service '{}' was not being monitored — threshold check skipped",
            params.service_name
        );
    }
    Ok(())
}

pub fn stop_metric_for_process(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let pid = parameters
        .get("pid")
        .and_then(|v| u64::try_from(v).ok())
        .map(|v| v as u32)
        .ok_or_else(|| MoxidizeError::Other("Missing required parameter: pid".into()))?;
    let max_cpu = parameters
        .get("metric_max_avg_cpu")
        .and_then(|v| f32::try_from(v).ok())
        .unwrap_or(0.0);
    let max_ram = parameters
        .get("metric_max_avg_ram")
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);
    let max_p95_cpu = parameters
        .get("metric_max_p95_cpu")
        .and_then(|v| f32::try_from(v).ok())
        .unwrap_or(0.0);
    let max_p95_ram = parameters
        .get("metric_max_p95_ram")
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);
    let spike_threshold = parameters
        .get("metric_spike_threshold")
        .and_then(|v| f32::try_from(v).ok())
        .unwrap_or(0.0);
    let max_spike_count = parameters
        .get("metric_max_spike_count")
        .and_then(|v| u64::try_from(v).ok())
        .map(|v| v as usize)
        .unwrap_or(0);

    let result = {
        if let Some((stopper, calc)) = state.process_metrics.remove(&pid) {
            stopper.store(false, std::sync::atomic::Ordering::Relaxed);
            Some(calc)
        } else {
            None
        }
    };
    if let Some(calc) = result {
        let calc = calc.lock().unwrap_or_else(|e| e.into_inner());
        if calc.samples > 0 {
            let (avg_ram, avg_cpu) = calc.calculate();
            if max_cpu > 0.0 && avg_cpu > max_cpu {
                return Err(MoxidizeError::Other(format!(
                    "Process {} average CPU {:.2} exceeded limit {:.2}",
                    pid, avg_cpu, max_cpu
                )));
            }
            if max_ram > 0 && avg_ram > max_ram {
                return Err(MoxidizeError::Other(format!(
                    "Process {} average RAM {} bytes exceeded limit {} bytes",
                    pid, avg_ram, max_ram
                )));
            }
            if max_p95_cpu > 0.0 {
                let p95 = calc.percentile_cpu(0.95);
                if p95 > max_p95_cpu {
                    return Err(MoxidizeError::Other(format!(
                        "Process {} p95 CPU {:.2} exceeded limit {:.2}",
                        pid, p95, max_p95_cpu
                    )));
                }
            }
            if max_p95_ram > 0 {
                let p95 = calc.percentile_ram(0.95);
                if p95 > max_p95_ram {
                    return Err(MoxidizeError::Other(format!(
                        "Process {} p95 RAM {} bytes exceeded limit {} bytes",
                        pid, p95, max_p95_ram
                    )));
                }
            }
            if spike_threshold > 0.0 {
                let spikes = calc.cpu_spike_count(spike_threshold);
                if spikes > max_spike_count {
                    return Err(MoxidizeError::Other(format!(
                        "Process {} had {} CPU spikes above {:.2} (limit {})",
                        pid, spikes, spike_threshold, max_spike_count
                    )));
                }
            }
        }
    }
    Ok(())
}
