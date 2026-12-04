use std::process::Command;

use moxidize_core::{
    action::network::{NetworkMode, NetworkParameters},
    err::{MoxidizeError, MoxidizeResult},
};

const FIREWALL_RULE_PREFIX: &str = "MoxidizeNetworkBlock";

fn firewall_rule_name(interface: &Option<String>) -> String {
    match interface {
        Some(iface) => format!("{}-{}", FIREWALL_RULE_PREFIX, iface),
        None => format!("{}-all", FIREWALL_RULE_PREFIX),
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

pub(super) fn apply_disruption(params: &NetworkParameters) -> MoxidizeResult<()> {
    match params.mode {
        NetworkMode::Disable => {
            for iface in resolve_interfaces(&params.interface)? {
                run_netsh(&["interface", "set", "interface", &iface, "disable"])?;
            }
        }
        NetworkMode::Firewall => {
            let rule_name = format!("name={}", firewall_rule_name(&params.interface));
            let iface_arg = params
                .interface
                .as_deref()
                .map(|i| format!("interface={}", i));
            let mut out_args = vec![
                "advfirewall",
                "firewall",
                "add",
                "rule",
                rule_name.as_str(),
                "dir=out",
                "action=block",
                "profile=any",
            ];
            let mut in_args = vec![
                "advfirewall",
                "firewall",
                "add",
                "rule",
                rule_name.as_str(),
                "dir=in",
                "action=block",
                "profile=any",
            ];
            if let Some(ref arg) = iface_arg {
                out_args.push(arg.as_str());
                in_args.push(arg.as_str());
            }
            run_netsh(&out_args)?;
            run_netsh(&in_args)?;
        }
    }
    Ok(())
}

pub(super) fn restore_connectivity(params: &NetworkParameters) -> MoxidizeResult<()> {
    match params.mode {
        NetworkMode::Disable => {
            for iface in resolve_interfaces(&params.interface)? {
                run_netsh(&["interface", "set", "interface", &iface, "enable"])?;
            }
        }
        NetworkMode::Firewall => {
            // Delete all rules for this interface's block name regardless of direction.
            let rule_name = format!("name={}", firewall_rule_name(&params.interface));
            run_netsh(&[
                "advfirewall",
                "firewall",
                "delete",
                "rule",
                rule_name.as_str(),
            ])?;
        }
    }
    Ok(())
}

/// Returns the list of interface names to act on.
/// If `interface` is `Some`, returns it as a single-element vec.
/// If `None`, enumerates all non-loopback connected interfaces via `netsh`.
fn resolve_interfaces(interface: &Option<String>) -> MoxidizeResult<Vec<String>> {
    if let Some(name) = interface {
        return Ok(vec![name.clone()]);
    }
    enumerate_interfaces()
}

/// Parses `netsh interface show interface` output and returns interface names
/// whose type is not "Loopback" and whose state is "Connected" or "Disconnected"
/// (i.e., real physical/virtual adapters, not the loopback).
fn enumerate_interfaces() -> MoxidizeResult<Vec<String>> {
    let output = Command::new("netsh")
        .args(["interface", "show", "interface"])
        .output()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run netsh: {}", e)))?;

    if !output.status.success() {
        return Err(MoxidizeError::Other(
            "netsh interface show interface failed".to_string(),
        ));
    }

    let names = super::netsh::parse_interface_names(&String::from_utf8_lossy(&output.stdout));
    if names.is_empty() {
        return Err(MoxidizeError::Other(
            "No non-loopback network interfaces found".to_string(),
        ));
    }
    Ok(names)
}

fn run_netsh(args: &[&str]) -> MoxidizeResult<()> {
    let status = Command::new("netsh")
        .args(args)
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run netsh: {}", e)))?;
    if !status.success() {
        return Err(MoxidizeError::Other(format!(
            "netsh {} exited with status {}",
            args.join(" "),
            status
        )));
    }
    Ok(())
}
