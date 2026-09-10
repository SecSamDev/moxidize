use std::{collections::BTreeMap, process::Command};

use moxidize_core::{
    api::agent::{BuildCommand, BuildResult, BuildTask},
    err::{MoxidizeError, MoxidizeResult},
};

use crate::{api, common::CancellationToken, state::AgentState};

const BUILDER_COMMANDS_ENV: &str = "AGENT_BUILDER_COMMANDS";

pub fn execute_build(task: &BuildTask, state: &AgentState) -> BuildResult {
    match run_build(task, state) {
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

fn run_build(task: &BuildTask, state: &AgentState) -> MoxidizeResult<String> {
    let work_dir = std::env::temp_dir().join(format!("moxidize-build-{}", &task.name));
    let source_dir = work_dir.join("source");
    let output_dir = work_dir.join("output");
    std::fs::create_dir_all(&source_dir)
        .map_err(|e| MoxidizeError::Other(format!("Cannot create source dir: {}", e)))?;
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| MoxidizeError::Other(format!("Cannot create output dir: {}", e)))?;

    // Download source archive from the server's file store. `execute_build`
    // runs synchronously on the main WS loop, not via spawn_action, so there's
    // no external cancellation to wire in — a fresh, never-signalled token
    // just leaves this bounded by download_file's own per-attempt timeout.
    let downloaded = api::download_file(&task.source_url, &CancellationToken::new())?;
    let archive_name = std::path::Path::new(&task.source_url)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("source.archive");
    let archive_in_source = source_dir.join(archive_name);
    std::fs::rename(&downloaded, &archive_in_source)
        .map_err(|e| MoxidizeError::Other(format!("Cannot move source archive: {}", e)))?;

    let source_dir_str = source_dir
        .to_str()
        .ok_or_else(|| MoxidizeError::Other("Invalid source dir path".into()))?;
    let output_dir_str = output_dir
        .to_str()
        .ok_or_else(|| MoxidizeError::Other("Invalid output dir path".into()))?;

    // Try named build command override first, then fall back to task.build_command
    let raw_cmd = resolve_build_command(&task.build_command, state);

    log::info!("Running build '{}': {}", task.name, raw_cmd);
    let status = shell_command(&raw_cmd)
        .env("SOURCE_DIR", source_dir_str)
        .env("OUTPUT_DIR", output_dir_str)
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Failed to launch build command: {}", e)))?;
    if !status.success() {
        return Err(MoxidizeError::Other(format!(
            "Build command for '{}' exited with status {}",
            task.name,
            status.code().unwrap_or(-1)
        )));
    }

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

/// If `command` matches a named command in the role config (or env), return the template; otherwise return command as-is.
fn resolve_build_command(command: &str, state: &AgentState) -> String {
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
