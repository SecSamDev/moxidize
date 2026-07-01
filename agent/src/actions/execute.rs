use std::{io::Read, time::Instant};

use moxidize_core::{action::execute::ExecuteParameters, err::{MoxidizeError, MoxidizeResult}, parameters::TestParameters};

pub fn execute_command(parameters: &TestParameters) -> MoxidizeResult<()> {
    let params: ExecuteParameters = parameters.try_into()?;
    let mut command = std::process::Command::new(&params.command);
    command.args(&params.args);
    if let Some(dir) = &params.working_dir {
        command.current_dir(dir);
    }
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|e| MoxidizeError::Io(format!("Failed to launch '{}': {}", params.command, e)))?;
    let deadline = Instant::now() + params.timeout;

    let exit_code = loop {
        match child.try_wait().map_err(|e| MoxidizeError::Io(format!("Failed to wait on '{}': {}", params.command, e)))? {
            Some(status) => break status.code().unwrap_or(-1),
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(MoxidizeError::Timeout(format!(
                        "Command '{}' timed out after {:?}",
                        params.command, params.timeout
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };

    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_end(&mut stdout_bytes);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_end(&mut stderr_bytes);
    }

    if exit_code != params.expected_exit {
        let s_out: String = String::from_utf8_lossy(&stdout_bytes).chars().take(4096).collect();
        let s_err: String = String::from_utf8_lossy(&stderr_bytes).chars().take(4096).collect();
        if !s_out.is_empty() { log::warn!("'{}' stdout: {}", params.command, s_out); }
        if !s_err.is_empty() { log::warn!("'{}' stderr: {}", params.command, s_err); }
        return Err(MoxidizeError::Other(format!(
            "Command '{}' exited with code {} (expected {})",
            params.command, exit_code, params.expected_exit
        )));
    }
    if !stdout_bytes.is_empty() {
        log::info!("'{}' stdout: {}", params.command, String::from_utf8_lossy(&stdout_bytes).chars().take(4096).collect::<String>());
    }
    log::info!("Executed '{}' → exit {}", params.command, exit_code);
    Ok(())
}
