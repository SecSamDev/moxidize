use std::time::{Duration, Instant};

use moxidize_core::{
    action::names::{CONDITION_COMMAND, CONDITION_INTERVAL_MS, CONDITION_TIMEOUT_MS},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn wait_for_condition(parameters: &TestParameters) -> MoxidizeResult<()> {
    let command = parameters
        .get(CONDITION_COMMAND)
        .ok_or_else(|| MoxidizeError::InvalidInput(format!("WaitForCondition: missing '{CONDITION_COMMAND}'")))?;
    let command: String = command
        .try_into()
        .map_err(|_| MoxidizeError::InvalidInput(format!("WaitForCondition: '{CONDITION_COMMAND}' must be a string")))?;

    let interval_ms: u64 = parameters
        .get(CONDITION_INTERVAL_MS)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(2_000);
    let interval = Duration::from_millis(interval_ms);

    let timeout_ms: u64 = parameters
        .get(CONDITION_TIMEOUT_MS)
        .and_then(|v| u64::try_from(v).ok())
        .ok_or_else(|| MoxidizeError::InvalidInput(format!("WaitForCondition: missing '{CONDITION_TIMEOUT_MS}'")))?;
    let timeout = Duration::from_millis(timeout_ms);

    let started = Instant::now();
    let mut attempts: u32 = 0;

    loop {
        if started.elapsed() >= timeout {
            return Err(MoxidizeError::Timeout(format!(
                "WaitForCondition timed out after {timeout_ms}ms ({attempts} attempt(s))"
            )));
        }

        let status = if cfg!(target_os = "windows") {
            std::process::Command::new("cmd")
                .args(["/C", &command])
                .status()
        } else {
            std::process::Command::new("sh")
                .args(["-c", &command])
                .status()
        };

        attempts += 1;
        match status {
            Ok(s) if s.success() => {
                log::debug!("WaitForCondition: command succeeded after {attempts} attempt(s)");
                return Ok(());
            }
            Ok(s) => {
                log::debug!(
                    "WaitForCondition: attempt {attempts} exited {:?}, retrying in {interval_ms}ms",
                    s.code()
                );
            }
            Err(e) => {
                log::warn!("WaitForCondition: attempt {attempts} failed to run command: {e}");
            }
        }

        let remaining = timeout.saturating_sub(started.elapsed());
        std::thread::sleep(interval.min(remaining));
    }
}
