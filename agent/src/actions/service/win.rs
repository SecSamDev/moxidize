use std::time::{Instant, Duration};

use moxidize_core::{action::service::ServiceCommand, parameters::TestParameters, err::{MoxidizeResult, MoxidizeError}};
use windows_erg::service;

pub fn stop_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    service::stop(&parameters.name)
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn start_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    service::start(&parameters.name)
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}

pub fn service_is_running(parameters: &TestParameters) -> MoxidizeResult<()> {
    use windows_erg::service::ServiceState;
    
    let parameters: ServiceCommand = parameters.try_into()?;
    let start = Instant::now();
    let max_duration = parameters.timeout;

    loop {
        let now = Instant::now();
        if now > start + max_duration {
            return Err(MoxidizeError::Other("Service startup timeout".to_string()));
        }

        match service::query(&parameters.name) {
            Ok(status) => {
                // Check if service has transitioned out of start_pending state
                if status.state != ServiceState::StartPending {
                    return Ok(());
                }
            }
            Err(e) => return Err(MoxidizeError::Other(e.to_string())),
        }

        std::thread::sleep(Duration::from_millis(500));
    }
}

pub fn restart_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    use windows_erg::service::ServiceState;
    
    let parameters: ServiceCommand = parameters.try_into()?;
    let restart_timeout = Duration::from_secs(10);

    // Stop the service
    service::stop(&parameters.name)
        .map_err(|e| MoxidizeError::Other(e.to_string()))?;

    // Wait for service to stop
    let start = Instant::now();
    loop {
        let now = Instant::now();
        if now > start + restart_timeout {
            return Err(MoxidizeError::Other("Service restart: stop timeout".to_string()));
        }

        match service::query(&parameters.name) {
            Ok(status) => {
                if status.state == ServiceState::Stopped {
                    break;
                }
            }
            Err(e) => return Err(MoxidizeError::Other(e.to_string())),
        }

        std::thread::sleep(Duration::from_millis(500));
    }

    // Start the service
    service::start(&parameters.name)
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}

/// Query a service and return its process ID if available.
/// Used by metrics collection to identify service processes.
pub fn get_service_process_id(name: &str) -> MoxidizeResult<u32> {
    service::query(name)
        .map(|status| status.process_id)
        .map_err(|e| MoxidizeError::Other(e.to_string()))
}