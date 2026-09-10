use std::{process::Command, thread};

use moxidize_core::{
    action::network::{NetworkMode, NetworkParameters},
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameters,
};

pub fn disrupt_network_start(parameters: &TestParameters) -> MoxidizeResult<()> {
    let params: NetworkParameters = parameters.try_into()?;
    apply_disruption(&params)?;
    if let Some(duration) = params.duration {
        log::warn!("DisruptNetwork: duration mode active — iptables rules will not be cleaned up if the agent crashes before restoration");
        thread::sleep(duration);
        if let Err(e) = restore_connectivity(&params) {
            log::warn!("DisruptNetwork: failed to restore connectivity after duration: {}. Manual cleanup may be required.", e);
        }
    }
    Ok(())
}

pub fn disrupt_network_stop(parameters: &TestParameters) -> MoxidizeResult<()> {
    let params: NetworkParameters = parameters.try_into()?;
    restore_connectivity(&params)
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn apply_disruption(params: &NetworkParameters) -> MoxidizeResult<()> {
    match params.mode {
        NetworkMode::Disable => {
            for iface in resolve_interfaces(&params.interface)? {
                run_ip(&["link", "set", &iface, "down"])?;
            }
        }
        NetworkMode::Firewall => {
            let (in_iface_flag, out_iface_flag) = iface_flags(&params.interface);
            // Use -C to check before -I to avoid stacking duplicate rules
            if run_iptables(&build_iptables_args(
                "-C",
                "INPUT",
                &in_iface_flag,
                "-j",
                "DROP",
            ))
            .is_err()
            {
                run_iptables(&build_iptables_args(
                    "-I",
                    "INPUT",
                    &in_iface_flag,
                    "-j",
                    "DROP",
                ))?;
            }
            if run_iptables(&build_iptables_args(
                "-C",
                "OUTPUT",
                &out_iface_flag,
                "-j",
                "DROP",
            ))
            .is_err()
            {
                run_iptables(&build_iptables_args(
                    "-I",
                    "OUTPUT",
                    &out_iface_flag,
                    "-j",
                    "DROP",
                ))?;
            }
        }
    }
    Ok(())
}

fn restore_connectivity(params: &NetworkParameters) -> MoxidizeResult<()> {
    match params.mode {
        NetworkMode::Disable => {
            for iface in resolve_interfaces(&params.interface)? {
                run_ip(&["link", "set", &iface, "up"])?;
            }
        }
        NetworkMode::Firewall => {
            let (in_iface_flag, out_iface_flag) = iface_flags(&params.interface);
            // Best-effort: ignore errors in case the rules were already removed.
            let _ = run_iptables(&build_iptables_args(
                "-D",
                "INPUT",
                &in_iface_flag,
                "-j",
                "DROP",
            ));
            let _ = run_iptables(&build_iptables_args(
                "-D",
                "OUTPUT",
                &out_iface_flag,
                "-j",
                "DROP",
            ));
        }
    }
    Ok(())
}

fn resolve_interfaces(interface: &Option<String>) -> MoxidizeResult<Vec<String>> {
    if let Some(name) = interface {
        return Ok(vec![name.clone()]);
    }
    enumerate_interfaces()
}

/// Returns `(inbound_flag, outbound_flag)` for iptables `-i`/`-o` options.
/// Each flag is either an empty string (match all) or e.g. `"-i eth0"`.
fn iface_flags(interface: &Option<String>) -> (Option<String>, Option<String>) {
    match interface {
        Some(name) => (Some(format!("-i {}", name)), Some(format!("-o {}", name))),
        None => (None, None),
    }
}

/// Builds an iptables argument list. `iface_flag` is an optional pre-formatted
/// "-i <name>" / "-o <name>" fragment that is split and inserted before the target.
fn build_iptables_args<'a>(
    op: &'a str,
    chain: &'a str,
    iface_flag: &'a Option<String>,
    jump: &'a str,
    target: &'a str,
) -> Vec<&'a str> {
    let mut args = vec![op, chain];
    if let Some(flag) = iface_flag {
        for part in flag.split_whitespace() {
            args.push(part);
        }
    }
    args.push(jump);
    args.push(target);
    args
}

/// Enumerates non-loopback interfaces from `ip -o link show`.
fn enumerate_interfaces() -> MoxidizeResult<Vec<String>> {
    let output = Command::new("ip")
        .args(["-o", "link", "show"])
        .output()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run 'ip link': {}", e)))?;

    if !output.status.success() {
        return Err(MoxidizeError::Other("'ip -o link show' failed".to_string()));
    }

    // Each line: "1: lo: <LOOPBACK,UP,...> ..."
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut names = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.splitn(3, ' ').collect();
        if parts.len() < 2 {
            continue;
        }
        let name = parts[1].trim_end_matches(':');
        if name == "lo" {
            continue;
        }
        names.push(name.to_string());
    }
    if names.is_empty() {
        return Err(MoxidizeError::Other(
            "No non-loopback network interfaces found".to_string(),
        ));
    }
    Ok(names)
}

fn run_ip(args: &[&str]) -> MoxidizeResult<()> {
    let status = Command::new("ip")
        .args(args)
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run 'ip': {}", e)))?;
    if !status.success() {
        return Err(MoxidizeError::Other(format!(
            "'ip {}' exited with status {}",
            args.join(" "),
            status
        )));
    }
    Ok(())
}

fn run_iptables(args: &[&str]) -> MoxidizeResult<()> {
    let status = Command::new("iptables")
        .args(args)
        .status()
        .map_err(|e| MoxidizeError::Other(format!("Failed to run 'iptables': {}", e)))?;
    if !status.success() {
        return Err(MoxidizeError::Other(format!(
            "'iptables {}' exited with status {}",
            args.join(" "),
            status
        )));
    }
    Ok(())
}
