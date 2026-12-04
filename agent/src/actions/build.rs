use std::{collections::BTreeMap, path::Path, process::Command, time::Duration};

use moxidize_core::{
    api::agent::{BuildCommand, BuildResult, BuildTask},
    err::{MoxidizeError, MoxidizeResult},
};

use crate::{actions::process::run_bounded, api, common::CancellationToken, state::AgentState};

const BUILDER_COMMANDS_ENV: &str = "AGENT_BUILDER_COMMANDS";

/// Longest a build command may run before it is stopped.
const BUILD_TIMEOUT: Duration = Duration::from_secs(3600);

/// Runs a build to completion. Meant for a background thread (`AgentState::spawn_build`):
/// downloading, building and uploading take as long as they take. `command` is the build
/// command already resolved against the role's named commands.
pub fn execute_build(task: &BuildTask, command: &str, token: &CancellationToken) -> BuildResult {
    match run_build(task, command, token) {
        Ok(artifact_url) => BuildResult {
            name: task.name.clone(),
            success: true,
            error: None,
            artifact_url: Some(artifact_url),
        },
        Err(e) => BuildResult {
            name: task.name.clone(),
            success: false,
            error: Some(e.to_string()),
            artifact_url: None,
        },
    }
}

fn shell_command(cmd: &str) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut c = Command::new("cmd");
        c.args(["/C", cmd]);
        c
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    }
}

fn run_build(task: &BuildTask, raw_cmd: &str, token: &CancellationToken) -> MoxidizeResult<String> {
    let work_dir = std::env::temp_dir().join(format!("moxidize-build-{}", &task.name));
    let source_dir = work_dir.join("source");
    let output_dir = work_dir.join("output");
    std::fs::create_dir_all(&source_dir)
        .map_err(|e| MoxidizeError::Other(format!("Cannot create source dir: {}", e)))?;
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| MoxidizeError::Other(format!("Cannot create output dir: {}", e)))?;

    // Download source archive from the server's file store.
    let downloaded = api::download_file(&task.source_url, token)?;
    let archive_name = std::path::Path::new(&task.source_url)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("source.archive");
    let archive_in_source = source_dir.join(archive_name);
    super::download::move_file(&downloaded, &archive_in_source)
        .map_err(|e| MoxidizeError::Other(format!("Cannot move source archive: {}", e)))?;

    log::info!("Running build '{}': {}", task.name, raw_cmd);
    run_build_command(raw_cmd, &source_dir, &output_dir, BUILD_TIMEOUT, token)
        .map_err(|e| MoxidizeError::Other(format!("Build command for '{}': {}", task.name, e)))?;

    let artifact_path = output_dir.join(&task.output_artifact_name);
    let artifact_meta = artifact_path.metadata().map_err(|e| {
        MoxidizeError::Other(format!(
            "Expected artifact '{}' not found after build: {}",
            task.output_artifact_name, e
        ))
    })?;
    if !artifact_meta.is_file() {
        return Err(MoxidizeError::Other(format!(
            "Expected artifact '{}' is not a regular file after build",
            task.output_artifact_name
        )));
    }
    if artifact_meta.len() == 0 {
        return Err(MoxidizeError::Other(format!(
            "Expected artifact '{}' is empty (0 bytes) after build",
            task.output_artifact_name
        )));
    }

    api::upload_file(&task.output_artifact_name, artifact_path)?;
    Ok(format!("/_agent/file/{}", task.output_artifact_name))
}

/// Runs the build command with `SOURCE_DIR` and `OUTPUT_DIR` set. Fails on a non-zero exit,
/// after `timeout`, or when `token` is cancelled; the tail of stderr goes into the error.
fn run_build_command(
    command: &str,
    source_dir: &Path,
    output_dir: &Path,
    timeout: Duration,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let mut cmd = shell_command(command);
    cmd.env("SOURCE_DIR", source_dir)
        .env("OUTPUT_DIR", output_dir);
    let out = run_bounded(cmd, timeout, token, true)?;
    if out.success {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let tail: String = stderr
        .chars()
        .rev()
        .take(2000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Err(MoxidizeError::Other(format!(
        "exited with status {}: {}",
        out.code.unwrap_or(-1),
        tail.trim()
    )))
}

/// If `command` matches a named command in the role config (or env), return the template; otherwise return command as-is.
pub fn resolve_build_command(command: &str, state: &AgentState) -> String {
    let commands = load_build_commands(state);
    if let Some(template) = commands.get(command) {
        return template.clone();
    }
    command.to_string()
}

pub fn load_build_commands(state: &AgentState) -> BTreeMap<String, String> {
    let mut commands = BTreeMap::new();
    for cmd in &state.db.get_role_config().build_commands {
        commands.insert(cmd.name.clone(), cmd.command_template.clone());
    }
    if !commands.is_empty() {
        return commands;
    }
    parse_builder_commands(&std::env::var(BUILDER_COMMANDS_ENV).unwrap_or_default())
}

/// Format: `name=command_template||other-name=command_template`
fn parse_builder_commands(raw: &str) -> BTreeMap<String, String> {
    let mut commands = BTreeMap::new();
    for entry in raw.split("||") {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name, template)) = entry.split_once('=') else {
            continue;
        };
        commands.insert(name.trim().to_string(), template.trim().to_string());
    }
    commands
}

pub fn build_commands_from_env() -> Vec<BuildCommand> {
    parse_builder_commands(&std::env::var(BUILDER_COMMANDS_ENV).unwrap_or_default())
        .into_iter()
        .map(|(name, command_template)| BuildCommand {
            name,
            command_template,
            tags: Vec::new(),
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    fn run(command: &str, timeout: Duration, token: &CancellationToken) -> MoxidizeResult<()> {
        run_build_command(
            command,
            Path::new("/src"),
            Path::new("/out"),
            timeout,
            token,
        )
    }

    #[test]
    fn should_stop_a_build_that_runs_past_the_timeout() {
        let started = Instant::now();
        let result = run(
            "sleep 30",
            Duration::from_millis(300),
            &CancellationToken::new(),
        );
        assert!(
            matches!(result, Err(MoxidizeError::Timeout(_))),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn should_report_the_exit_status_and_stderr_of_a_failed_build() {
        let err = run(
            "echo compiler exploded >&2; exit 3",
            Duration::from_secs(30),
            &CancellationToken::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("status 3") && err.contains("compiler exploded"),
            "{err}"
        );
    }

    #[test]
    fn should_give_the_build_its_source_and_output_directories() {
        let result = run(
            "test \"$SOURCE_DIR\" = /src && test \"$OUTPUT_DIR\" = /out",
            Duration::from_secs(30),
            &CancellationToken::new(),
        );
        assert!(result.is_ok(), "{result:?}");
    }
}
