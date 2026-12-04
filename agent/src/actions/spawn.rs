use std::{collections::BTreeMap, process::Command, sync::mpsc::SyncSender};

use moxidize_core::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

use crate::{
    actions::process::{self, DEFAULT_PROCESS_TIMEOUT},
    common::{CancellationToken, StateEffect},
    state::AgentState,
};

const SPAWN_COMMANDS_ENV: &str = "AGENT_VM_SPAWN_COMMANDS";

pub fn spawn_vm(parameters: &TestParameters, state: &mut AgentState) -> MoxidizeResult<()> {
    let configured = load_spawn_commands(state);
    spawn_vm_with_commands(
        parameters,
        configured,
        &CancellationToken::new(),
        &state.state_effects_tx,
    )
}

/// Spawn a VM using pre-loaded spawn commands (suitable for running on a background thread
/// where `AgentState` is not accessible). A VM provisioned through the hypervisor is
/// reported on `effects` so the task result can carry its id; the shell-command fallback
/// cannot know it and reports nothing.
pub fn spawn_vm_with_commands(
    parameters: &TestParameters,
    configured_commands: BTreeMap<String, String>,
    token: &CancellationToken,
    effects: &SyncSender<StateEffect>,
) -> MoxidizeResult<()> {
    let template_id = get_string_parameter(parameters, "template_id")?;
    let requested_os = get_string_parameter(parameters, "requested_os").unwrap_or_default();

    // Prefer the abstract Hypervisor interface when available
    match crate::hypervisor::detect_hypervisor() {
        Ok(hv) => {
            log::info!("Using hypervisor to provision template='{}'", template_id);
            let vm = hv.provision(&template_id, token)?;
            log::info!("Provisioned VM id='{}' status={:?}", vm.id, vm.status);
            let _ = effects.send(StateEffect::RecordSpawnedVm(vm.id));
            return Ok(());
        }
        Err(e) => {
            log::debug!(
                "Hypervisor unavailable ({}), falling back to shell command",
                e
            );
        }
    }

    // Fallback: shell command from role config or environment variable
    let commands = if configured_commands.is_empty() {
        parse_spawn_commands(&std::env::var(SPAWN_COMMANDS_ENV).unwrap_or_default())
    } else {
        configured_commands
    };
    let command_template = commands.get(&template_id).ok_or_else(|| {
        MoxidizeError::Other(format!(
            "No VM spawn command configured for template '{}' in {}",
            template_id, SPAWN_COMMANDS_ENV
        ))
    })?;
    let command = render_command(command_template, &template_id, &requested_os);
    log::info!(
        "Executing SpawnVm command for template='{}' requested_os='{}'",
        template_id,
        requested_os
    );
    run_shell_command(&command, token)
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

fn run_shell_command(command: &str, token: &CancellationToken) -> MoxidizeResult<()> {
    #[cfg(target_os = "windows")]
    let mut shell = Command::new("cmd");
    #[cfg(target_os = "windows")]
    shell.args(["/C", command]);

    #[cfg(not(target_os = "windows"))]
    let mut shell = Command::new("sh");
    #[cfg(not(target_os = "windows"))]
    shell.args(["-c", command]);

    let output = process::run_bounded(shell, DEFAULT_PROCESS_TIMEOUT, token, true)?;

    if output.success {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output
        .code
        .map(|v| v.to_string())
        .unwrap_or_else(|| "signal".into());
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
        assert_eq!(
            commands.get("w11").map(|v| v.as_str()),
            Some("echo {template_id}")
        );
        assert_eq!(
            commands.get("ubuntu").map(|v| v.as_str()),
            Some("echo {requested_os}")
        );
    }

    /// Run: `cargo test -p moxidize-agent -- --ignored real_windows_without_hyperv`
    #[test]
    #[ignore = "needs a Windows host without the Hyper-V role"]
    #[cfg(target_os = "windows")]
    fn real_windows_without_hyperv_should_use_the_spawn_command_fallback() {
        let marker = std::env::temp_dir().join(format!("moxidize-spawn-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let mut parameters = TestParameters::new();
        parameters.insert("template_id", "tpl".to_string().into());
        let commands = BTreeMap::from([(
            "tpl".to_string(),
            format!("echo {{template_id}}> {}", marker.display()),
        )]);
        let (effects, received) = std::sync::mpsc::sync_channel(4);

        let detected = crate::hypervisor::detect_hypervisor();
        let spawned =
            spawn_vm_with_commands(&parameters, commands, &CancellationToken::new(), &effects);

        let ran = std::fs::read_to_string(&marker);
        let _ = std::fs::remove_file(&marker);
        assert!(detected.is_err(), "the host reports a hypervisor");
        assert!(spawned.is_ok(), "the fallback failed: {spawned:?}");
        assert_eq!(ran.unwrap().trim(), "tpl");
        assert!(received.try_recv().is_err(), "no VM id is reported by the fallback");
    }

    #[test]
    fn should_render_placeholders() {
        let command = render_command(
            "spawn --template {template_id} --os {requested_os}",
            "w11",
            "Windows",
        );
        assert_eq!(command, "spawn --template w11 --os Windows");
    }
}
