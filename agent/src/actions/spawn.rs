use std::{collections::BTreeMap, process::Command};

use moxidize_core::{err::{MoxidizeError, MoxidizeResult}, parameters::TestParameters};

use crate::state::AgentState;

const SPAWN_COMMANDS_ENV: &str = "AGENT_VM_SPAWN_COMMANDS";

pub fn spawn_vm(parameters: &TestParameters, state: &mut AgentState) -> MoxidizeResult<()> {
    let template_id = get_string_parameter(parameters, "template_id")?;
    let requested_os = get_string_parameter(parameters, "requested_os").unwrap_or_default();
    let commands = load_spawn_commands(state);
    let command_template = commands.get(&template_id).ok_or_else(|| {
        MoxidizeError::Other(format!(
            "No VM spawn command configured for template '{}' in {}",
            template_id, SPAWN_COMMANDS_ENV
        ))
    })?;
    let command = render_command(command_template, &template_id, &requested_os);
    log::info!("Executing SpawnVm command for template='{}' requested_os='{}'", template_id, requested_os);
    run_shell_command(&command)
}

fn get_string_parameter(parameters: &TestParameters, key: &str) -> MoxidizeResult<String> {
    let value = parameters
        .get(key)
        .ok_or_else(|| MoxidizeError::Other(format!("Missing SpawnVm parameter '{}'", key)))?;
    value
        .try_into()
        .map_err(|_| MoxidizeError::Other(format!("SpawnVm parameter '{}' must be a string", key)))
}

fn load_spawn_commands(state: &AgentState) -> BTreeMap<String, String> {
    let mut commands = BTreeMap::new();
    for template in &state.db.get_role_config().vm_spawn_templates {
        commands.insert(template.id.clone(), template.command.clone());
    }
    if !commands.is_empty() {
        return commands;
    }
    parse_spawn_commands(&std::env::var(SPAWN_COMMANDS_ENV).unwrap_or_default())
}

fn parse_spawn_commands(raw: &str) -> BTreeMap<String, String> {
    // Format: template-id=command with {template_id} and {requested_os} placeholders||other-template=command
    let mut commands = BTreeMap::new();
    for entry in raw.split("||") {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let mut parts = entry.splitn(2, '=');
        let Some(template_id) = parts.next() else {
            continue;
        };
        let Some(command) = parts.next() else {
            continue;
        };
        let template_id = template_id.trim();
        let command = command.trim();
        if template_id.is_empty() || command.is_empty() {
            continue;
        }
        commands.insert(template_id.to_string(), command.to_string());
    }
    commands
}

fn render_command(command: &str, template_id: &str, requested_os: &str) -> String {
    command
        .replace("{template_id}", template_id)
        .replace("{requested_os}", requested_os)
}

fn run_shell_command(command: &str) -> MoxidizeResult<()> {
    #[cfg(target_os = "windows")]
    let output = Command::new("cmd")
        .args(["/C", command])
        .output()
        .map_err(|e| MoxidizeError::Other(format!("Cannot execute SpawnVm command: {}", e)))?;

    #[cfg(not(target_os = "windows"))]
    let output = Command::new("sh")
        .args(["-c", command])
        .output()
        .map_err(|e| MoxidizeError::Other(format!("Cannot execute SpawnVm command: {}", e)))?;

    if output.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code().map(|v| v.to_string()).unwrap_or_else(|| "signal".into());
    Err(MoxidizeError::Other(format!(
        "SpawnVm command failed (exit={}): stdout='{}' stderr='{}'",
        code,
        stdout.trim(),
        stderr.trim()
    )))
}

#[cfg(test)]
mod tst {
    use super::*;

    #[test]
    fn should_parse_spawn_command_map() {
        let commands = parse_spawn_commands("w11=echo {template_id}||ubuntu=echo {requested_os}");
        assert_eq!(commands.get("w11").map(|v| v.as_str()), Some("echo {template_id}"));
        assert_eq!(commands.get("ubuntu").map(|v| v.as_str()), Some("echo {requested_os}"));
    }

    #[test]
    fn should_render_placeholders() {
        let command = render_command("spawn --template {template_id} --os {requested_os}", "w11", "Windows");
        assert_eq!(command, "spawn --template w11 --os Windows");
    }
}
