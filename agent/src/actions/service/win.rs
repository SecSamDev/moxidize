use std::time::Duration;

use moxidize_core::{
    action::service::ServiceCommand,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};
use windows_erg::service;

pub fn stop_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    service::stop(&parameters.name).map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn start_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    service::start(&parameters.name).map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn service_is_running(parameters: &TestParameters) -> MoxidizeResult<()> {
    use windows_erg::service::ServiceState;

    let parameters: ServiceCommand = parameters.try_into()?;
    let name = parameters.name.clone();
    super::poll_until_or_timeout(parameters.timeout, "Service startup timeout", move || {
        let status = service::query(&name).map_err(|e| MoxidizeError::Other(e.to_string()))?;
        if status.state == ServiceState::Running {
            return Ok(true);
        }
        if status.state != ServiceState::StartPending {
            return Err(MoxidizeError::Other(format!(
                "Service '{}' reached unexpected state: {:?}",
                name, status.state
            )));
        }
        Ok(false)
    })
}

pub fn restart_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    use windows_erg::service::ServiceState;

    let parameters: ServiceCommand = parameters.try_into()?;
    let name = parameters.name.clone();

    service::stop(&name).map_err(|e| MoxidizeError::Other(e.to_string()))?;

    super::poll_until_or_timeout(
        Duration::from_secs(10),
        "Service restart: stop timeout",
        || {
            let status = service::query(&name).map_err(|e| MoxidizeError::Other(e.to_string()))?;
            Ok(status.state == ServiceState::Stopped)
        },
    )?;

    service::start(&name).map_err(|e| MoxidizeError::Other(e.to_string()))
}

/// Query a service and return its process ID if available.
/// Used by metrics collection to identify service processes.
pub fn get_service_process_id(name: &str) -> MoxidizeResult<u32> {
    service::query(name)
        .map(|status| status.process_id)
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}
