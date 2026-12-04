use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use crate::common::CancellationToken;

#[cfg(target_os = "linux")]
mod linux;
mod taskkill;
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

/// Most bytes kept of each captured stream. A noisy process is still drained to the
/// end, but only the first part is kept.
pub const MAX_CAPTURE_BYTES: usize = 1024 * 1024;

/// How long to wait for the reader threads once the child has exited. A background
/// process that inherited the pipe keeps it open, and would otherwise stall the wait.
const PIPE_JOIN_LIMIT: Duration = Duration::from_secs(2);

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
    // Its own process group, so a timeout or cancellation stops what the child started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    if capture_output {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    let mut child = command
        .spawn()
        .map_err(|e| MoxidizeError::Other(format!("Failed to launch process: {}", e)))?;
    // Drain the pipes while the child runs: a process writing more than the pipe
    // buffer would otherwise block forever and be killed by the timeout.
    let stdout_reader = child.stdout.take().map(drain_in_thread);
    let stderr_reader = child.stderr.take().map(drain_in_thread);
    let deadline = Instant::now() + timeout;
    loop {
        let waited = child
            .try_wait()
            .map_err(|e| MoxidizeError::Other(format!("Failed to wait on process: {}", e)))?;
        match waited {
            Some(status) => return Ok(read_output(status, stdout_reader, stderr_reader)),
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
    #[cfg(unix)]
    // SAFETY: killpg only sends a signal; the child leads the group it was started in.
    unsafe {
        libc::killpg(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Output of one pipe being read by a background thread.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
}

fn drain_in_thread<R: Read + Send + 'static>(mut pipe: R) -> Drain {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let shared = buf.clone();
    let (tx, done) = mpsc::channel();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut kept = shared.lock().unwrap_or_else(|p| p.into_inner());
                    let room = MAX_CAPTURE_BYTES.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
        let _ = tx.send(());
    });
    Drain { buf, done }
}

impl Drain {
    /// What was read, waiting at most [`PIPE_JOIN_LIMIT`] for the pipe to reach its end.
    fn finish(self) -> Vec<u8> {
        let _ = self.done.recv_timeout(PIPE_JOIN_LIMIT);
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

fn read_output(
    status: std::process::ExitStatus,
    stdout: Option<Drain>,
    stderr: Option<Drain>,
) -> ChildOutput {
    ChildOutput {
        success: status.success(),
        code: status.code(),
        stdout: stdout.map(Drain::finish).unwrap_or_default(),
        stderr: stderr.map(Drain::finish).unwrap_or_default(),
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

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    #[cfg(unix)]
    #[test]
    fn should_cap_captured_output() {
        let token = CancellationToken::new();
        let out = run_bounded(
            sh("head -c 5000000 /dev/zero"),
            Duration::from_secs(30),
            &token,
            true,
        )
        .unwrap();
        assert!(out.success);
        assert_eq!(out.stdout.len(), MAX_CAPTURE_BYTES);
    }

    #[cfg(unix)]
    #[test]
    fn should_not_hang_when_a_background_process_keeps_the_pipe_open() {
        let token = CancellationToken::new();
        let started = Instant::now();
        let out = run_bounded(
            sh("echo done; sleep 30 >/dev/null 2>&1 & exit 0"),
            Duration::from_secs(30),
            &token,
            true,
        );
        // The sleeper inherited stdout, which stays open for 30 s.
        let out = out.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("done"));
    }

    #[cfg(unix)]
    #[test]
    fn should_kill_the_whole_process_group_on_timeout() {
        let pid_file = std::env::temp_dir().join(format!("mox-pg-{}.pid", std::process::id()));
        let token = CancellationToken::new();
        let script = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let result = run_bounded(sh(&script), Duration::from_millis(500), &token, false);
        assert!(matches!(result, Err(MoxidizeError::Timeout(_))));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let _ = std::fs::remove_file(&pid_file);
        let mut alive = true;
        for _ in 0..50 {
            // Signal 0 only probes; ESRCH means the process is gone.
            alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if alive {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!alive, "the grandchild outlived its group");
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
