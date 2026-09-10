use std::process::Command;

use moxidize_core::{
    action::process::ProcessKillParameters,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::common::CancellationToken;

use super::{run_bounded, DEFAULT_PROCESS_TIMEOUT};

/// Signal names `pkill` may be asked to send — anything else is rejected
/// rather than spliced unvalidated into the `pkill` argument list.
const ALLOWED_SIGNALS: &[&str] = &[
    "SIGKILL", "SIGTERM", "SIGINT", "SIGHUP", "SIGQUIT", "SIGUSR1", "SIGUSR2", "SIGSTOP", "SIGCONT",
];

pub fn disrupt_process_kill(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let params: ProcessKillParameters = parameters.try_into()?;
    let args = build_pkill_args(&params)?;
    run_pkill(&args, token)
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// Builds the `pkill` argument list for `params`, defaulting to `SIGKILL` when
/// no signal is given, and requiring an exact process-name match (`-x`) so a
/// substring/regex match doesn't kill unintended processes. Without
/// performing the actual `Command` invocation.
fn build_pkill_args(params: &ProcessKillParameters) -> MoxidizeResult<Vec<String>> {
    let signal = params
        .signal
        .clone()
        .unwrap_or_else(|| "SIGKILL".to_string());
    let normalized = signal.trim().to_uppercase();
    if !ALLOWED_SIGNALS.contains(&normalized.as_str()) {
        return Err(MoxidizeError::InvalidInput(format!(
            "DisruptProcessKill: unknown signal '{signal}' — expected one of {ALLOWED_SIGNALS:?}"
        )));
    }
    Ok(vec![
        "-x".to_string(),
        format!("-{normalized}"),
        params.process_name.clone(),
    ])
}

fn run_pkill(args: &[String], token: &CancellationToken) -> MoxidizeResult<()> {
    let mut command = Command::new("pkill");
    command.args(args);
    let output = run_bounded(command, DEFAULT_PROCESS_TIMEOUT, token, false)?;
    // pkill exits 1 when no processes matched — not treated as a hard error,
    // since the target process may have already exited.
    if !output.success && output.code != Some(1) {
        return Err(MoxidizeError::Other(format!(
            "'pkill {}' exited with code {:?}",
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
    fn should_build_default_sigkill_args_when_signal_absent() {
        let params = ProcessKillParameters {
            process_name: "nginx".to_string(),
            signal: None,
        };

        let args = build_pkill_args(&params).expect("should build args");

        assert_eq!(args, vec!["-x", "-SIGKILL", "nginx"]);
    }

    #[test]
    fn should_build_args_with_explicit_signal() {
        let params = ProcessKillParameters {
            process_name: "nginx".to_string(),
            signal: Some("SIGTERM".to_string()),
        };

        let args = build_pkill_args(&params).expect("should build args");

        assert_eq!(args, vec!["-x", "-SIGTERM", "nginx"]);
    }

    #[test]
    fn should_normalize_lowercase_signal_name() {
        let params = ProcessKillParameters {
            process_name: "nginx".to_string(),
            signal: Some("sigterm".to_string()),
        };

        let args = build_pkill_args(&params).expect("should build args");

        assert_eq!(args, vec!["-x", "-SIGTERM", "nginx"]);
    }

    #[test]
    fn should_reject_unknown_signal() {
        let params = ProcessKillParameters {
            process_name: "nginx".to_string(),
            signal: Some("l".to_string()),
        };

        let result = build_pkill_args(&params);

        assert!(matches!(result, Err(MoxidizeError::InvalidInput(_))));
    }
}
