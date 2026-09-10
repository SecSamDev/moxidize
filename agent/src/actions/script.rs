use moxidize_core::{
    action::names::{SCRIPT_BODY, SCRIPT_SHELL},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    actions::process::{self, DEFAULT_PROCESS_TIMEOUT},
    common::CancellationToken,
};

pub fn run_script(parameters: &TestParameters, token: &CancellationToken) -> MoxidizeResult<()> {
    let script = parameters.get(SCRIPT_BODY).ok_or_else(|| {
        MoxidizeError::InvalidInput(format!("RunScript: missing '{SCRIPT_BODY}'"))
    })?;
    let script: String = script.try_into().map_err(|_| {
        MoxidizeError::InvalidInput(format!("RunScript: '{SCRIPT_BODY}' must be a string"))
    })?;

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
        DEFAULT_PROCESS_TIMEOUT,
        token,
        false,
    );
    let _ = std::fs::remove_file(&tmp_path);
    let output = result?;

    if !output.success {
        return Err(MoxidizeError::Other(format!(
            "RunScript: script exited with code {:?}",
            output.code
        )));
    }
    Ok(())
}
