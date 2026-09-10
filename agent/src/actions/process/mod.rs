use std::{
    io::Read,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use crate::common::CancellationToken;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod win;

#[cfg(target_os = "linux")]
pub use linux::disrupt_process_kill;
#[cfg(target_os = "windows")]
pub use win::disrupt_process_kill;

/// Interval between `try_wait()` polls — short enough that cancellation and
/// timeouts are noticed promptly, long enough not to busy-loop.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Generous hard cap for actions with no per-call timeout parameter of their
/// own. The real bound in that case is meant to come from the task's own
/// duration limit via `token` cancellation; this is only a backstop.
pub const DEFAULT_PROCESS_TIMEOUT: Duration = Duration::from_secs(3600);

pub struct ChildOutput {
    /// Mirrors `ExitStatus::success()` — false for both a non-zero exit code
    /// and termination by signal, unlike `code == 0` which a `None` code
    /// (signal termination) would otherwise be mistaken for.
    pub success: bool,
    /// `None` if the process was terminated by a signal rather than exiting
    /// with a code.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Run `command` to completion without ever blocking the calling thread longer
/// than `timeout`, and stop early if `token` is cancelled.
///
/// Replaces `Command::status()`/`Command::output()`, whose blocking wait has no
/// way to be interrupted from outside — previously the single largest cause of
/// background action threads (and the child process underneath them) outliving
/// the task that spawned them: a task timeout would abandon the thread, but
/// nothing ever told the still-running child process to stop.
pub fn run_bounded(
    mut command: Command,
    timeout: Duration,
    token: &CancellationToken,
    capture_output: bool,
) -> MoxidizeResult<ChildOutput> {
    command.stdin(Stdio::null());
    if capture_output {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    let mut child = command
        .spawn()
        .map_err(|e| MoxidizeError::Other(format!("Failed to launch process: {}", e)))?;
    let deadline = Instant::now() + timeout;
    loop {
        let waited = child
            .try_wait()
            .map_err(|e| MoxidizeError::Other(format!("Failed to wait on process: {}", e)))?;
        match waited {
            Some(status) => return Ok(read_output(&mut child, status)),
            None if token.is_cancelled() => {
                kill_and_reap(&mut child);
                return Err(MoxidizeError::Other("Action was cancelled".into()));
            }
            None if Instant::now() >= deadline => {
                kill_and_reap(&mut child);
                return Err(MoxidizeError::Timeout(format!(
                    "Process did not exit within {:?}",
                    timeout
                )));
            }
            None => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn read_output(child: &mut Child, status: std::process::ExitStatus) -> ChildOutput {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_end(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_end(&mut stderr);
    }
    ChildOutput {
        success: status.success(),
        code: status.code(),
        stdout,
        stderr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep_command(seconds: u64) -> Command {
        if cfg!(target_os = "windows") {
            let mut c = Command::new("cmd");
            c.args([
                "/C",
                "ping",
                "-n",
                &(seconds + 1).to_string(),
                "127.0.0.1",
                ">",
                "NUL",
            ]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg(seconds.to_string());
            c
        }
    }

    #[test]
    fn should_return_exit_code_when_process_finishes_before_timeout() {
        let command = if cfg!(target_os = "windows") {
            let mut c = Command::new("cmd");
            c.args(["/C", "exit", "0"]);
            c
        } else {
            Command::new("true")
        };
        let token = CancellationToken::new();
        let result = run_bounded(command, Duration::from_secs(30), &token, false).unwrap();
        assert!(result.success);
        assert_eq!(result.code, Some(0));
    }

    #[test]
    fn should_kill_process_and_return_timeout_error_when_deadline_elapses() {
        let token = CancellationToken::new();
        let result = run_bounded(sleep_command(30), Duration::from_millis(200), &token, false);
        assert!(matches!(result, Err(MoxidizeError::Timeout(_))));
    }

    #[test]
    fn should_kill_process_and_return_error_when_token_is_cancelled() {
        let token = CancellationToken::new();
        token.cancel();
        let result = run_bounded(sleep_command(30), Duration::from_secs(30), &token, false);
        assert!(result.is_err());
        assert!(!matches!(result, Err(MoxidizeError::Timeout(_))));
    }
}
