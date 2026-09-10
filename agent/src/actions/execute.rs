use moxidize_core::{
    action::execute::ExecuteParameters,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{actions::process, common::CancellationToken};

pub fn execute_command(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let params: ExecuteParameters = parameters.try_into()?;
    let mut command = std::process::Command::new(&params.command);
    command.args(&params.args);
    if let Some(dir) = &params.working_dir {
        command.current_dir(dir);
    }

    let output =
        process::run_bounded(command, params.timeout, token, true).map_err(|e| match e {
            MoxidizeError::Timeout(_) => MoxidizeError::Timeout(format!(
                "Command '{}' timed out after {:?}",
                params.command, params.timeout
            )),
            other => other,
        })?;
    let exit_code = output.code.unwrap_or(-1);
    let stdout_bytes = output.stdout;
    let stderr_bytes = output.stderr;

    if exit_code != params.expected_exit {
        let s_out: String = String::from_utf8_lossy(&stdout_bytes)
            .chars()
            .take(4096)
            .collect();
        let s_err: String = String::from_utf8_lossy(&stderr_bytes)
            .chars()
            .take(4096)
            .collect();
        if !s_out.is_empty() {
            log::warn!("'{}' stdout: {}", params.command, s_out);
        }
        if !s_err.is_empty() {
            log::warn!("'{}' stderr: {}", params.command, s_err);
        }
        return Err(MoxidizeError::Other(format!(
            "Command '{}' exited with code {} (expected {})",
            params.command, exit_code, params.expected_exit
        )));
    }
    if !stdout_bytes.is_empty() {
        log::info!(
            "'{}' stdout: {}",
            params.command,
            String::from_utf8_lossy(&stdout_bytes)
                .chars()
                .take(4096)
                .collect::<String>()
        );
    }
    log::info!("Executed '{}' → exit {}", params.command, exit_code);
    Ok(())
}
