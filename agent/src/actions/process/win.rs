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
    let args = super::taskkill::build_taskkill_args(&params)?;
    run_taskkill(&args, token)
}

// ── helpers ──────────────────────────────────────────────────────────────────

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
