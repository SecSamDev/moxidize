use moxidize_core::{
    action::names::{
        SCRIPT_BODY, SCRIPT_CAPTURE_OUTPUT, SCRIPT_SAVE_OUTPUT, SCRIPT_SHELL,
        SCRIPT_STDOUT_CONTAINS, SCRIPT_TIMEOUT,
    },
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
};

use std::time::Duration;

use crate::{
    actions::process::{self, DEFAULT_PROCESS_TIMEOUT},
    common::CancellationToken,
};

/// Largest captured output that is logged or uploaded.
pub const MAX_SAVED_OUTPUT: usize = 1024 * 1024;

/// Optional RunScript parameters beyond the script body and shell.
#[derive(Debug, Default, PartialEq)]
pub struct ScriptOptions {
    pub timeout: Option<Duration>,
    pub capture_output: bool,
    pub stdout_contains: Option<String>,
    pub save_output: Option<String>,
}

impl ScriptOptions {
    pub fn from_parameters(parameters: &TestParameters) -> MoxidizeResult<Self> {
        let timeout = match parameters.get(SCRIPT_TIMEOUT) {
            Some(v) => Some(Duration::try_from(v).map_err(|e| {
                MoxidizeError::InvalidInput(format!(
                    "RunScript: '{SCRIPT_TIMEOUT}' must be a duration such as \"120s\": {e}"
                ))
            })?),
            None => None,
        };
        let capture_output = match parameters.get(SCRIPT_CAPTURE_OUTPUT) {
            Some(TestParameter::Bool(b)) => *b,
            Some(TestParameter::Text(t)) if t == "true" || t == "false" => t == "true",
            Some(_) => {
                return Err(MoxidizeError::InvalidInput(format!(
                    "RunScript: '{SCRIPT_CAPTURE_OUTPUT}' must be a boolean"
                )))
            }
            None => false,
        };
        let text = |name: &str| -> MoxidizeResult<Option<String>> {
            match parameters.get(name) {
                Some(v) => String::try_from(v).map(Some).map_err(|_| {
                    MoxidizeError::InvalidInput(format!("RunScript: '{name}' must be a string"))
                }),
                None => Ok(None),
            }
        };
        let save_output = text(SCRIPT_SAVE_OUTPUT)?.filter(|n| !n.is_empty());
        if let Some(name) = &save_output {
            if name.contains(['/', '\\']) || name.contains("..") {
                return Err(MoxidizeError::InvalidInput(format!(
                    "RunScript: '{SCRIPT_SAVE_OUTPUT}' must be a plain file name, got '{name}'"
                )));
            }
        }
        Ok(ScriptOptions {
            timeout,
            capture_output,
            stdout_contains: text(SCRIPT_STDOUT_CONTAINS)?,
            save_output,
        })
    }

    fn needs_output(&self) -> bool {
        self.capture_output || self.stdout_contains.is_some() || self.save_output.is_some()
    }
}

/// Limits `output` to `max` bytes, cutting at a char boundary and appending a marker line.
pub fn truncate_output(output: &str, max: usize) -> String {
    if output.len() <= max {
        return output.to_string();
    }
    let mut end = max;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[output truncated: {} of {} bytes kept]\n",
        &output[..end],
        end,
        output.len()
    )
}

pub fn run_script(parameters: &TestParameters, token: &CancellationToken) -> MoxidizeResult<()> {
    let script = parameters.get(SCRIPT_BODY).ok_or_else(|| {
        MoxidizeError::InvalidInput(format!("RunScript: missing '{SCRIPT_BODY}'"))
    })?;
    let script: String = script.try_into().map_err(|_| {
        MoxidizeError::InvalidInput(format!("RunScript: '{SCRIPT_BODY}' must be a string"))
    })?;

    let options = ScriptOptions::from_parameters(parameters)?;
    let shell = parameters
        .get(SCRIPT_SHELL)
        .and_then(|v| String::try_from(v).ok());

    // Write script to a temp file, execute, then clean up.
    let tmp_dir = std::env::temp_dir();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();

    let (ext, cmd_builder): (&str, Box<dyn Fn(&std::path::Path) -> std::process::Command>) =
        if cfg!(target_os = "windows") {
            match shell.as_deref() {
                Some("powershell") | Some("ps") => (
                    "ps1",
                    Box::new(|p: &std::path::Path| {
                        let mut c = std::process::Command::new("powershell");
                        c.args(["-ExecutionPolicy", "Bypass", "-File"]);
                        c.arg(p);
                        c
                    }),
                ),
                _ => (
                    "bat",
                    Box::new(|p: &std::path::Path| {
                        let mut c = std::process::Command::new("cmd");
                        c.arg("/C");
                        c.arg(p);
                        c
                    }),
                ),
            }
        } else {
            let interp = shell.clone().unwrap_or_else(|| "sh".to_string());
            (
                "sh",
                Box::new(move |p: &std::path::Path| {
                    let mut c = std::process::Command::new(&interp);
                    c.arg(p);
                    c
                }),
            )
        };

    let tmp_path = tmp_dir.join(format!("moxidize_script_{}.{}", stamp, ext));

    std::fs::write(&tmp_path, &script).map_err(|e| {
        MoxidizeError::Other(format!("RunScript: failed to write temp file: {}", e))
    })?;

    if cfg!(unix) {
        let _ = std::process::Command::new("chmod")
            .arg("+x")
            .arg(&tmp_path)
            .status();
    }

    let result = process::run_bounded(
        cmd_builder(&tmp_path),
        options.timeout.unwrap_or(DEFAULT_PROCESS_TIMEOUT),
        token,
        options.needs_output(),
    );
    let _ = std::fs::remove_file(&tmp_path);
    let output = result.map_err(|e| match (e, options.timeout) {
        (MoxidizeError::Timeout(_), Some(t)) => {
            MoxidizeError::Timeout(format!("RunScript: script did not finish within {t:?}"))
        }
        (other, _) => other,
    })?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if options.capture_output {
        if !stdout.is_empty() {
            log::info!(
                "RunScript stdout:\n{}",
                truncate_output(&stdout, MAX_SAVED_OUTPUT)
            );
        }
        if !stderr.is_empty() {
            log::info!(
                "RunScript stderr:\n{}",
                truncate_output(&stderr, MAX_SAVED_OUTPUT)
            );
        }
    }
    if let Some(name) = &options.save_output {
        let mut combined = stdout.clone();
        if !stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&stderr);
        }
        let path = crate::common::create_file_in_temp(name);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, truncate_output(&combined, MAX_SAVED_OUTPUT)).map_err(|e| {
            MoxidizeError::Other(format!("RunScript: cannot write output file: {e}"))
        })?;
        let uploaded = crate::api::upload_file(name, path.clone());
        let _ = std::fs::remove_file(&path);
        uploaded?;
    }

    if !output.success {
        return Err(MoxidizeError::Other(format!(
            "RunScript: script exited with code {:?}",
            output.code
        )));
    }
    if let Some(needle) = &options.stdout_contains {
        if !stdout.contains(needle.as_str()) {
            return Err(MoxidizeError::Other(format!(
                "RunScript: stdout does not contain '{needle}'"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(items: &[(&str, TestParameter)]) -> TestParameters {
        let mut p = TestParameters::new();
        for (k, v) in items {
            p.insert(k, v.clone());
        }
        p
    }

    #[test]
    fn options_default_when_absent() {
        let o = ScriptOptions::from_parameters(&TestParameters::new()).unwrap();
        assert_eq!(o, ScriptOptions::default());
        assert!(!o.needs_output());
    }

    #[test]
    fn options_parse_all_fields() {
        let o = ScriptOptions::from_parameters(&params(&[
            (SCRIPT_TIMEOUT, TestParameter::Text("120s".into())),
            (SCRIPT_CAPTURE_OUTPUT, TestParameter::Bool(true)),
            (SCRIPT_STDOUT_CONTAINS, TestParameter::Text("ok".into())),
            (SCRIPT_SAVE_OUTPUT, TestParameter::Text("out.txt".into())),
        ]))
        .unwrap();
        assert_eq!(o.timeout, Some(Duration::from_secs(120)));
        assert!(o.capture_output);
        assert_eq!(o.stdout_contains.as_deref(), Some("ok"));
        assert_eq!(o.save_output.as_deref(), Some("out.txt"));
    }

    #[test]
    fn options_reject_bad_values() {
        let bad_timeout = params(&[(SCRIPT_TIMEOUT, TestParameter::Bool(true))]);
        assert!(ScriptOptions::from_parameters(&bad_timeout).is_err());
        let bad_name = params(&[(SCRIPT_SAVE_OUTPUT, TestParameter::Text("../x".into()))]);
        assert!(ScriptOptions::from_parameters(&bad_name).is_err());
    }

    #[test]
    fn truncate_keeps_short_output() {
        assert_eq!(truncate_output("abc", 10), "abc");
    }

    #[test]
    fn truncate_cuts_with_marker_on_char_boundary() {
        let out = truncate_output("aéé", 2);
        assert!(out.starts_with('a'));
        assert!(out.contains("[output truncated"));
        assert!(!out.contains('é'));
    }
}
