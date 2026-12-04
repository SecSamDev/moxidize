use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{err::MoxidizeError, parameters::TestParameters};

use super::{get_duration_field, get_f32_field, get_string_field, get_u64_field, names::*};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StartMetricsForProcess {
    pub pid: u32,
    pub sampling_frequency: Duration,
}

impl TryFrom<&TestParameters> for StartMetricsForProcess {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let pid = u32::try_from(get_u64_field(params, "pid")?)
            .map_err(|_| "Parameter \"pid\" is too large for a process id".to_string())?;
        let sampling_frequency = get_duration_field(params, "metric_sample_freq")
            .unwrap_or_else(|_| Duration::from_secs(1));
        Ok(Self {
            pid,
            sampling_frequency,
        })
    }
}
impl TryFrom<TestParameters> for StartMetricsForProcess {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StartMetricsForService {
    /// Name of the service
    pub service_name: String,
    /// Frecuency to take samples
    pub sampling_frequency: Duration,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StopMetricsForService {
    /// Name of the service
    pub service_name: String,
    /// Max CPU permitted for the service in % (Max 1.0 for 1 core)
    pub max_average_cpu: f32,
    /// Max PhysicalMemory permitted for the service in bytes
    pub max_average_ram: u64,
    /// Max p95 CPU permitted (0 = skip check)
    pub max_p95_cpu: f32,
    /// Max p95 RAM in bytes (0 = skip check)
    pub max_p95_ram: u64,
    /// CPU fraction that counts as a spike (0 = skip spike check)
    pub spike_threshold: f32,
    /// How many spikes are allowed before failing (0 = any spike fails)
    pub max_spike_count: u32,
}

impl TryFrom<&TestParameters> for StopMetricsForService {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let service_name = get_string_field(params, APP_SERVICE_NAME)?;
        let max_average_ram = get_u64_field(params, "metric_max_avg_ram")?;
        let max_average_cpu = get_f32_field(params, "metric_max_avg_cpu")?;
        let max_p95_cpu = params
            .get("metric_max_p95_cpu")
            .and_then(|v| f32::try_from(v).ok())
            .unwrap_or(0.0);
        let max_p95_ram = params
            .get("metric_max_p95_ram")
            .and_then(|v| u64::try_from(v).ok())
            .unwrap_or(0);
        let spike_threshold = params
            .get("metric_spike_threshold")
            .and_then(|v| f32::try_from(v).ok())
            .unwrap_or(0.0);
        let max_spike_count = params
            .get("metric_max_spike_count")
            .and_then(|v| u32::try_from(u64::try_from(v).ok()?).ok())
            .unwrap_or(0);
        Ok(Self {
            service_name,
            max_average_cpu,
            max_average_ram,
            max_p95_cpu,
            max_p95_ram,
            spike_threshold,
            max_spike_count,
        })
    }
}
impl TryFrom<TestParameters> for StopMetricsForService {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}

impl TryFrom<&TestParameters> for StartMetricsForService {
    type Error = MoxidizeError;
    fn try_from(params: &TestParameters) -> Result<Self, MoxidizeError> {
        let service_name = get_string_field(params, APP_SERVICE_NAME)?;
        let sampling_frequency = get_duration_field(params, "metric_sample_freq")?;
        Ok(Self {
            service_name,
            sampling_frequency,
        })
    }
}
impl TryFrom<TestParameters> for StartMetricsForService {
    type Error = MoxidizeError;
    fn try_from(value: TestParameters) -> Result<Self, MoxidizeError> {
        (&value).try_into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parameters::TestParameter;

    #[test]
    fn should_read_whole_number_thresholds_instead_of_skipping_the_check() {
        let mut params = TestParameters::new();
        params.insert(APP_SERVICE_NAME, TestParameter::Text("svc".into()));
        params.insert("metric_max_avg_ram", TestParameter::U64(1024));
        params.insert("metric_max_avg_cpu", TestParameter::U64(1));
        params.insert("metric_max_p95_cpu", TestParameter::U64(2));
        params.insert("metric_spike_threshold", TestParameter::U64(3));

        let stop = StopMetricsForService::try_from(&params).unwrap();

        assert_eq!(
            (stop.max_average_cpu, stop.max_p95_cpu, stop.spike_threshold),
            (1.0, 2.0, 3.0)
        );
    }

    #[test]
    fn should_refuse_a_pid_that_does_not_fit_instead_of_wrapping() {
        let mut params = TestParameters::new();
        params.insert("pid", TestParameter::U64(u64::from(u32::MAX) + 1));

        assert!(StartMetricsForProcess::try_from(&params).is_err());
    }
}
