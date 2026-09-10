use std::process::Command;

use moxidize_core::{
    action::process::ProcessKillParameters,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::common::CancellationToken;

use super::{run_bounded, DEFAULT_PROCESS_TIMEOUT};

pub fn disrupt_process_kill(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let params: ProcessKillParameters = parameters.try_into()?;
    let args = build_taskkill_args(&params);
    run_taskkill(&args, token)
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// Builds the `taskkill` argument list for `params`. `signal` is accepted for
/// parity with the Linux implementation but has no `taskkill` equivalent —
/// termination is always forceful (`/F`) on Windows. `/IM` matches by exact
/// image name, so there is no Linux-style substring-match risk here.
fn build_taskkill_args(params: &ProcessKillParameters) -> Vec<String> {
    vec![
        "/IM".to_string(),
        params.process_name.clone(),
        "/F".to_string(),
    ]
}

fn run_taskkill(args: &[String], token: &CancellationToken) -> MoxidizeResult<()> {
    let mut command = Command::new("taskkill");
    command.args(args);
    let output = run_bounded(command, DEFAULT_PROCESS_TIMEOUT, token, false)?;
    // Exit code 128 means no matching process was found — not treated as a
    // hard error, since the target process may have already exited.
    if !output.success && output.code != Some(128) {
        return Err(MoxidizeError::Other(format!(
            "'taskkill {}' exited with code {:?}",
            args.join(" "),
            output.code
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_build_taskkill_args() {
        let params = ProcessKillParameters {
            process_name: "nginx.exe".to_string(),
            signal: None,
        };

        let args = build_taskkill_args(&params);

        assert_eq!(args, vec!["/IM", "nginx.exe", "/F"]);
    }
}
