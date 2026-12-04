use std::{path::PathBuf, process::Command, time::Duration};

use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use crate::{actions::process::run_bounded, common::CancellationToken};

/// Bound for every hypervisor call made through the default constructors.
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// Bound for copying a template's disks.
#[cfg(target_os = "linux")]
pub const CLONE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Runs a hypervisor command-line tool (`virsh`, `virt-clone`) without ever
/// blocking longer than its timeout, and stops early when the token is cancelled.
pub struct ToolRunner {
    program: PathBuf,
    leading_args: Vec<String>,
    timeout: Duration,
}

impl ToolRunner {
    /// `virt-clone` against the system libvirt daemon. Copying a template's disks takes
    /// far longer than any other call, hence the generous bound.
    #[cfg(target_os = "linux")]
    pub fn virt_clone() -> Self {
        Self {
            leading_args: vec!["--connect".into(), "qemu:///system".into()],
            ..Self::with_program("virt-clone", CLONE_TIMEOUT)
        }
    }

    /// `virsh` against the system libvirt daemon: the default URI differs between
    /// root and a normal user.
    #[cfg(target_os = "linux")]
    pub fn virsh() -> Self {
        Self {
            leading_args: vec!["-c".into(), "qemu:///system".into()],
            ..Self::with_program("virsh", DEFAULT_TOOL_TIMEOUT)
        }
    }

    /// Points the runner at any program; tests use it with a stub script.
    pub fn with_program(program: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            program: program.into(),
            leading_args: Vec::new(),
            timeout,
        }
    }

    /// Trimmed stdout, or an error carrying stderr when the tool fails.
    pub fn run(&self, args: &[&str], token: &CancellationToken) -> MoxidizeResult<String> {
        let name = self.program.display();
        let mut command = Command::new(&self.program);
        command.args(&self.leading_args).args(args);
        let output = run_bounded(command, self.timeout, token, true)
            .map_err(|e| MoxidizeError::Other(format!("{name}: {e}")))?;
        if !output.success {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MoxidizeError::Other(format!(
                "{name} failed: {}",
                stderr.trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

/// Stub tools for tests of the code that drives a hypervisor tool.
#[cfg(all(test, target_os = "linux"))]
pub mod test_support {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    /// Writes an executable stub tool and returns its path. The stub is run once
    /// with `--probe` (which must exit 0 at once) so that a later call does not hit
    /// "text file busy": another test thread forking while the file was being
    /// written still holds its write descriptor.
    pub fn stub(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-hv-runner-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tool.sh");
        std::fs::write(
            &path,
            format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{body}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..40 {
            match std::process::Command::new(&path).arg("--probe").output() {
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(50))
                }
                _ => break,
            }
        }
        path
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::test_support::stub;
    use super::*;
    use std::time::Instant;

    #[test]
    fn should_time_out_a_hung_tool_instead_of_blocking() {
        let runner = ToolRunner::with_program(stub("hung", "sleep 30"), Duration::from_millis(200));
        let started = Instant::now();

        let timed_out = runner.run(&[], &CancellationToken::new());
        assert!(timed_out.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));

        let token = CancellationToken::new();
        token.cancel();
        let started = Instant::now();
        let cancelled =
            ToolRunner::with_program(stub("hung2", "sleep 30"), Duration::from_secs(30))
                .run(&[], &token);
        assert!(cancelled.is_err());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
