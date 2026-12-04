use std::sync::Mutex;

use moxidize_core::{
    action::metrics::StopMetricsForService,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{common::MetricCalculator, state::AgentState};

/// The limits of a `Stop...` action; a zero disables its check.
struct Limits {
    max_average_cpu: f32,
    max_average_ram: u64,
    max_p95_cpu: f32,
    max_p95_ram: u64,
    spike_threshold: f32,
    max_spike_count: usize,
}

impl Limits {
    fn any_set(&self) -> bool {
        self.max_average_cpu > 0.0
            || self.max_average_ram > 0
            || self.max_p95_cpu > 0.0
            || self.max_p95_ram > 0
            || self.spike_threshold > 0.0
    }
}

/// Fails when what was sampled broke a limit. A limit that had nothing to check (the
/// monitored process ended before a sample was taken) is a failure too: passing would
/// report a check that never ran.
fn check_limits(
    label: &str,
    calc: &Mutex<MetricCalculator>,
    limits: &Limits,
) -> MoxidizeResult<()> {
    let calc = calc.lock().unwrap_or_else(|e| e.into_inner());
    if calc.samples == 0 {
        if limits.any_set() {
            return Err(MoxidizeError::Other(format!(
                "{label}: no samples were collected, so the limits could not be checked"
            )));
        }
        return Ok(());
    }
    let (avg_ram, avg_cpu) = calc.calculate();
    if limits.max_average_cpu > 0.0 && avg_cpu > limits.max_average_cpu {
        return Err(MoxidizeError::Other(format!(
            "{label} average CPU {:.2} exceeded limit {:.2}",
            avg_cpu, limits.max_average_cpu
        )));
    }
    if limits.max_average_ram > 0 && avg_ram > limits.max_average_ram {
        return Err(MoxidizeError::Other(format!(
            "{label} average RAM {} bytes exceeded limit {} bytes",
            avg_ram, limits.max_average_ram
        )));
    }
    if limits.max_p95_cpu > 0.0 {
        let p95 = calc.percentile_cpu(0.95);
        if p95 > limits.max_p95_cpu {
            return Err(MoxidizeError::Other(format!(
                "{label} p95 CPU {:.2} exceeded limit {:.2}",
                p95, limits.max_p95_cpu
            )));
        }
    }
    if limits.max_p95_ram > 0 {
        let p95 = calc.percentile_ram(0.95);
        if p95 > limits.max_p95_ram {
            return Err(MoxidizeError::Other(format!(
                "{label} p95 RAM {} bytes exceeded limit {} bytes",
                p95, limits.max_p95_ram
            )));
        }
    }
    if limits.spike_threshold > 0.0 {
        let spikes = calc.cpu_spike_count(limits.spike_threshold);
        if spikes > limits.max_spike_count {
            return Err(MoxidizeError::Other(format!(
                "{label} had {} CPU spikes above {:.2} (limit {})",
                spikes, limits.spike_threshold, limits.max_spike_count
            )));
        }
    }
    Ok(())
}

fn not_monitored(label: &str) -> MoxidizeError {
    MoxidizeError::Other(format!(
        "{label} was not being monitored: start its metrics first"
    ))
}

pub fn stop_metric_for_service(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let params: StopMetricsForService = parameters.try_into()?;
    let label = format!("Service '{}'", params.service_name);
    let (stopper, calc) = state
        .service_metrics
        .remove(&params.service_name)
        .ok_or_else(|| not_monitored(&label))?;
    stopper.store(false, std::sync::atomic::Ordering::Relaxed);
    check_limits(
        &label,
        &calc,
        &Limits {
            max_average_cpu: params.max_average_cpu,
            max_average_ram: params.max_average_ram,
            max_p95_cpu: params.max_p95_cpu,
            max_p95_ram: params.max_p95_ram,
            spike_threshold: params.spike_threshold,
            max_spike_count: params.max_spike_count as usize,
        },
    )
}

pub fn stop_metric_for_process(
    parameters: &TestParameters,
    state: &mut AgentState,
) -> MoxidizeResult<()> {
    let pid = parameters
        .get("pid")
        .and_then(|v| u64::try_from(v).ok())
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| MoxidizeError::Other("Missing or invalid required parameter: pid".into()))?;
    let f32_of = |name: &str| {
        parameters
            .get(name)
            .and_then(|v| f32::try_from(v).ok())
            .unwrap_or(0.0)
    };
    let u64_of = |name: &str| {
        parameters
            .get(name)
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(0)
    };
    let limits = Limits {
        max_average_cpu: f32_of("metric_max_avg_cpu"),
        max_average_ram: u64_of("metric_max_avg_ram"),
        max_p95_cpu: f32_of("metric_max_p95_cpu"),
        max_p95_ram: u64_of("metric_max_p95_ram"),
        spike_threshold: f32_of("metric_spike_threshold"),
        max_spike_count: usize::try_from(u64_of("metric_max_spike_count")).unwrap_or(usize::MAX),
    };
    let label = format!("Process {pid}");
    let (stopper, calc) = state
        .process_metrics
        .remove(&pid)
        .ok_or_else(|| not_monitored(&label))?;
    stopper.store(false, std::sync::atomic::Ordering::Relaxed);
    check_limits(&label, &calc, &limits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::MetricCalculator;
    use moxidize_core::parameters::TestParameter;
    use std::sync::{atomic::AtomicBool, mpsc::sync_channel, Arc};

    fn stop_service_params(max_cpu: f64) -> TestParameters {
        let mut p = TestParameters::default();
        p.insert("$service", TestParameter::Text("svc".into()));
        p.insert("metric_max_avg_ram", TestParameter::U64(0));
        p.insert("metric_max_avg_cpu", TestParameter::F64(max_cpu));
        p
    }

    fn state_monitoring_service(samples: &[(u64, f32)]) -> AgentState {
        let mut state = AgentState::new(sync_channel(1).0);
        let mut calc = MetricCalculator::new();
        for (ram, cpu) in samples {
            calc.add(*ram, *cpu);
        }
        state.service_metrics.insert(
            "svc".into(),
            (Arc::new(AtomicBool::new(true)), Arc::new(Mutex::new(calc))),
        );
        state
    }

    #[test]
    fn should_fail_stopping_metrics_that_were_never_started() {
        let mut state = AgentState::new(sync_channel(1).0);
        let err = stop_metric_for_service(&stop_service_params(0.5), &mut state).unwrap_err();
        assert!(err.to_string().contains("not being monitored"), "{err}");

        let mut p = TestParameters::default();
        p.insert("pid", TestParameter::U64(4242));
        let err = stop_metric_for_process(&p, &mut state).unwrap_err();
        assert!(err.to_string().contains("not being monitored"), "{err}");
    }

    #[test]
    fn should_fail_a_limit_check_that_had_no_samples_to_check() {
        let mut state = state_monitoring_service(&[]);
        let err = stop_metric_for_service(&stop_service_params(0.5), &mut state).unwrap_err();
        assert!(err.to_string().contains("no samples"), "{err}");
    }

    #[test]
    fn should_pass_when_no_limit_is_set_even_without_samples() {
        let mut state = state_monitoring_service(&[]);
        assert!(stop_metric_for_service(&stop_service_params(0.0), &mut state).is_ok());
    }

    #[test]
    fn should_still_fail_an_average_above_the_limit() {
        let mut state = state_monitoring_service(&[(1, 0.9), (1, 0.9)]);
        assert!(stop_metric_for_service(&stop_service_params(0.5), &mut state).is_err());
    }

    #[test]
    fn should_reject_a_pid_that_does_not_fit_in_u32() {
        let mut state = AgentState::new(sync_channel(1).0);
        let mut p = TestParameters::default();
        p.insert("pid", TestParameter::U64(u64::from(u32::MAX) + 1));
        let err = stop_metric_for_process(&p, &mut state).unwrap_err();
        assert!(err.to_string().contains("pid"), "{err}");
    }
}
