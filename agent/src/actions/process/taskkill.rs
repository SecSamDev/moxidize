//! Arguments for `taskkill`, kept apart from `win.rs` so they are tested on every platform.
use moxidize_core::{
    action::process::ProcessKillParameters,
    err::{MoxidizeError, MoxidizeResult},
};

/// Builds the `taskkill` argument list. `taskkill` has no signals, only two ways to end
/// a process: `SIGKILL` (the default) maps to `/F`, `SIGTERM` to a request to close
/// (no `/F`). Any other signal is refused instead of being quietly turned into a kill.
/// Image names carry `.exe`; it is added when missing so `myapp` and `myapp.exe` both work.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn build_taskkill_args(params: &ProcessKillParameters) -> MoxidizeResult<Vec<String>> {
    let signal = params
        .signal
        .as_deref()
        .map(|s| s.trim().to_uppercase())
        .unwrap_or_else(|| "SIGKILL".to_string());
    let force = match signal.as_str() {
        "SIGKILL" => true,
        "SIGTERM" => false,
        other => {
            return Err(MoxidizeError::InvalidInput(format!(
                "DisruptProcessKill: signal '{other}' is not supported on Windows (use SIGKILL or SIGTERM)"
            )))
        }
    };
    let name = params.process_name.trim();
    let image = if name.to_ascii_lowercase().ends_with(".exe") {
        name.to_string()
    } else {
        format!("{name}.exe")
    };
    let mut args = vec!["/IM".to_string(), image];
    if force {
        args.push("/F".to_string());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(name: &str, signal: Option<&str>) -> ProcessKillParameters {
        ProcessKillParameters {
            process_name: name.to_string(),
            signal: signal.map(str::to_string),
        }
    }

    #[test]
    fn should_force_kill_by_default_and_keep_an_existing_exe_suffix() {
        assert_eq!(
            build_taskkill_args(&params("nginx.exe", None)).unwrap(),
            vec!["/IM", "nginx.exe", "/F"]
        );
    }

    #[test]
    fn should_add_the_exe_suffix_when_it_is_missing() {
        assert_eq!(
            build_taskkill_args(&params("nginx", Some("sigkill"))).unwrap(),
            vec!["/IM", "nginx.exe", "/F"]
        );
        assert_eq!(
            build_taskkill_args(&params("NGINX.EXE", None)).unwrap()[1],
            "NGINX.EXE"
        );
    }

    #[test]
    fn should_ask_the_process_to_close_for_sigterm() {
        assert_eq!(
            build_taskkill_args(&params("nginx", Some("SIGTERM"))).unwrap(),
            vec!["/IM", "nginx.exe"]
        );
    }

    #[test]
    fn should_refuse_a_signal_windows_cannot_send() {
        let err = build_taskkill_args(&params("nginx", Some("SIGHUP"))).unwrap_err();
        assert!(matches!(err, MoxidizeError::InvalidInput(_)));
    }
}
