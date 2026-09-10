use moxidize_core::{
    action::service::ServiceCommand,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn stop_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    run_systemctl(&["stop", &parameters.name])
}

pub fn start_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    run_systemctl(&["start", &parameters.name])
}

pub fn restart_service(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    run_systemctl(&["restart", &parameters.name])
}

pub fn service_is_running(parameters: &TestParameters) -> MoxidizeResult<()> {
    let parameters: ServiceCommand = parameters.try_into()?;
    let name = parameters.name.clone();
    super::poll_until_or_timeout(parameters.timeout, "Service startup timeout", move || {
        let output = std::process::Command::new("systemctl")
            .args(["is-active", &name])
            .output()
            .map_err(|e| MoxidizeError::Other(e.to_string()))?;
        match String::from_utf8_lossy(&output.stdout).trim() {
            "active" => Ok(true),
            "failed" => Err(MoxidizeError::Other(format!(
                "Service {} entered failed state",
                name
            ))),
            _ => Ok(false),
        }
    })
}

pub fn get_service_process_id(name: &str) -> MoxidizeResult<u32> {
    let output = std::process::Command::new("systemctl")
        .args(["show", "-p", "MainPID", "--value", name])
        .output()
        .map_err(|e| MoxidizeError::Other(e.to_string()))?;

    let pid_str = String::from_utf8_lossy(&output.stdout);
    let pid: u32 = pid_str
        .trim()
        .parse()
        .map_err(|_| MoxidizeError::Other(format!("Cannot parse MainPID for service {}", name)))?;

    if pid == 0 {
        return Err(MoxidizeError::Other(format!(
            "Service {} has no running process",
            name
        )));
    }

    Ok(pid)
}

fn run_systemctl(args: &[&str]) -> MoxidizeResult<()> {
    let status = std::process::Command::new("systemctl")
        .args(args)
        .status()
        .map_err(|e| MoxidizeError::Other(e.to_string()))?;

    if status.success() {
        Ok(())
    } else {
        Err(MoxidizeError::Other(format!(
            "systemctl {} exited with status {}",
            args.join(" "),
            status.code().unwrap_or(-1)
        )))
    }
}
