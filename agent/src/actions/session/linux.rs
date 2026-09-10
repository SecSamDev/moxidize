use std::process::Command;

use moxidize_core::{
    action::names::SESSION_USERNAME,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    actions::process::{run_bounded, DEFAULT_PROCESS_TIMEOUT},
    common::CancellationToken,
};

pub fn start_user_session(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let args = build_start_session_args(parameters)?;
    run_systemd_run(&args, token)
}

pub fn close_user_session(
    parameters: &TestParameters,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let args = build_close_session_args(parameters)?;
    run_loginctl(&args, token)
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn get_username(parameters: &TestParameters) -> MoxidizeResult<String> {
    parameters
        .get(SESSION_USERNAME)
        .ok_or_else(|| {
            MoxidizeError::InvalidInput(format!("StartUserSession: missing '{SESSION_USERNAME}'"))
        })?
        .try_into()
        .map_err(|_| {
            MoxidizeError::InvalidInput(format!(
                "StartUserSession: '{SESSION_USERNAME}' must be a string"
            ))
        })
}

/// Builds the `systemd-run` argument list that starts an interactive session
/// scope for `username`, without performing the actual `Command` invocation.
fn build_start_session_args(parameters: &TestParameters) -> MoxidizeResult<Vec<String>> {
    let username = get_username(parameters)?;
    Ok(vec![
        format!("--uid={}", username),
        "--scope".to_string(),
        "--collect".to_string(),
        "--quiet".to_string(),
        "true".to_string(),
    ])
}

/// Builds the `loginctl` argument list that terminates all sessions for `username`.
fn build_close_session_args(parameters: &TestParameters) -> MoxidizeResult<Vec<String>> {
    let username = get_username(parameters)?;
    Ok(vec!["terminate-user".to_string(), username])
}

fn run_systemd_run(args: &[String], token: &CancellationToken) -> MoxidizeResult<()> {
    let mut command = Command::new("systemd-run");
    command.args(args);
    let output = run_bounded(command, DEFAULT_PROCESS_TIMEOUT, token, false)?;
    if !output.success {
        return Err(MoxidizeError::Other(format!(
            "'systemd-run {}' exited with code {:?}",
            args.join(" "),
            output.code
        )));
    }
    Ok(())
}

fn run_loginctl(args: &[String], token: &CancellationToken) -> MoxidizeResult<()> {
    let mut command = Command::new("loginctl");
    command.args(args);
    let output = run_bounded(command, DEFAULT_PROCESS_TIMEOUT, token, false)?;
    if !output.success {
        return Err(MoxidizeError::Other(format!(
            "'loginctl {}' exited with code {:?}",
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
    fn should_return_error_for_missing_username_on_start_user_session() {
        let parameters = TestParameters::new();

        let result = build_start_session_args(&parameters);

        assert!(matches!(result, Err(MoxidizeError::InvalidInput(_))));
    }

    #[test]
    fn should_build_correct_systemd_run_args_when_username_present() {
        let mut parameters = TestParameters::new();
        parameters.insert(
            SESSION_USERNAME,
            moxidize_core::parameters::TestParameter::Text("alice".to_string()),
        );

        let args = build_start_session_args(&parameters).expect("should build args");

        assert_eq!(
            args,
            vec!["--uid=alice", "--scope", "--collect", "--quiet", "true"]
        );
    }

    #[test]
    fn should_return_error_for_missing_username_on_close_user_session() {
        let parameters = TestParameters::new();

        let result = build_close_session_args(&parameters);

        assert!(matches!(result, Err(MoxidizeError::InvalidInput(_))));
    }

    #[test]
    fn should_build_correct_loginctl_args_when_username_present() {
        let mut parameters = TestParameters::new();
        parameters.insert(
            SESSION_USERNAME,
            moxidize_core::parameters::TestParameter::Text("alice".to_string()),
        );

        let args = build_close_session_args(&parameters).expect("should build args");

        assert_eq!(args, vec!["terminate-user", "alice"]);
    }
}
