use moxidize_core::api::agent::VmStatus;
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use super::Hypervisor;
use super::VmInfo;

/// Escape a string for safe embedding in a PowerShell double-quoted string.
/// Backtick is the PS escape character; dollar signs and embedded quotes must be escaped.
fn ps_escape(s: &str) -> String {
    s.replace('`', "``").replace('"', "`\"").replace('$', "`$")
}

pub struct HyperVHypervisor {
    max_vms: u32,
}

impl HyperVHypervisor {
    pub fn new() -> MoxidizeResult<Self> {
        #[cfg(not(target_os = "windows"))]
        return Err(MoxidizeError::Other(
            "Hyper-V is only available on Windows".to_string(),
        ));

        #[cfg(target_os = "windows")]
        Ok(Self { max_vms: 8 })
    }

    fn run_ps(&self, script: &str) -> MoxidizeResult<String> {
        let output = std::process::Command::new("powershell")
            .args(["-NonInteractive", "-Command", script])
            .output()
            .map_err(|e| MoxidizeError::Other(format!("PowerShell error: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MoxidizeError::Other(format!("PowerShell failed: {stderr}")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

impl Hypervisor for HyperVHypervisor {
    fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>> {
        let raw = self.run_ps("Get-VM | ConvertTo-Json -Depth 2")?;
        if raw.is_empty() || raw == "null" {
            return Ok(vec![]);
        }
        let vms: Vec<serde_json::Value> = serde_json::from_str(&raw)
            .or_else(|_| serde_json::from_str(&format!("[{raw}]")))
            .map_err(|e| MoxidizeError::Other(format!("Cannot parse VM list: {e}")))?;
        Ok(vms
            .into_iter()
            .map(|v| VmInfo {
                id: v["Id"].as_str().unwrap_or("").to_string(),
                name: v["Name"].as_str().unwrap_or("").to_string(),
                template_id: v["Notes"].as_str().unwrap_or("").to_string(),
                status: match v["State"].as_str().unwrap_or("") {
                    "Running" => VmStatus::Ready,
                    "Starting" => VmStatus::Starting,
                    "Stopping" | "Saved" | "Off" => VmStatus::Stopping,
                    _ => VmStatus::Failed,
                },
                ip_address: None,
            })
            .collect())
    }

    fn provision(&self, template_id: &str) -> MoxidizeResult<VmInfo> {
        let safe_template = ps_escape(template_id);
        let script = format!(
            r#"
            $checkpoint = Get-VMSnapshot -VMName "{safe_template}" -ErrorAction Stop | Select-Object -First 1
            $vm = New-VM -Name "mox-$(New-Guid)" -MemoryStartupBytes 4GB
            $vm | Set-VMProcessor -Count 2
            Restore-VMSnapshot -VMName $vm.Name -Name $checkpoint.Name -Confirm:$false
            Start-VM -VMName $vm.Name
            $vm.Id.ToString()
            "#
        );
        let vm_id = self.run_ps(&script)?;
        Ok(VmInfo {
            id: vm_id.clone(),
            name: format!("mox-{vm_id}"),
            template_id: template_id.to_string(),
            status: VmStatus::Starting,
            ip_address: None,
        })
    }

    fn deprovision(&self, vm_id: &str) -> MoxidizeResult<()> {
        let safe_id = ps_escape(vm_id);
        let script =
            format!(r#"Stop-VM -Id "{safe_id}" -Force -TurnOff; Remove-VM -Id "{safe_id}" -Force"#);
        self.run_ps(&script)?;
        Ok(())
    }

    fn vm_status(&self, vm_id: &str) -> MoxidizeResult<VmStatus> {
        let safe_id = ps_escape(vm_id);
        let script = format!(r#"(Get-VM -Id "{safe_id}").State"#);
        let state = self.run_ps(&script)?;
        Ok(match state.as_str() {
            "Running" => VmStatus::Ready,
            "Starting" => VmStatus::Starting,
            "Stopping" | "Saved" | "Off" => VmStatus::Stopping,
            _ => VmStatus::Failed,
        })
    }

    fn available_capacity(&self) -> u32 {
        let vms = self.list_vms().unwrap_or_default();
        self.max_vms.saturating_sub(vms.len() as u32)
    }

    fn max_capacity(&self) -> u32 {
        self.max_vms
    }

    fn snapshot(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()> {
        let script = build_checkpoint_script(&ps_escape(vm_id), &ps_escape(snapshot_name));
        self.run_ps(&script)?;
        Ok(())
    }

    fn restore(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()> {
        let script = build_restore_script(&ps_escape(vm_id), &ps_escape(snapshot_name));
        self.run_ps(&script)?;
        Ok(())
    }
}

/// Builds the PowerShell script that creates a named checkpoint of `vm_id`,
/// without performing the actual PowerShell invocation.
fn build_checkpoint_script(safe_vm_id: &str, safe_snapshot_name: &str) -> String {
    format!(r#"Checkpoint-VM -Id "{safe_vm_id}" -SnapshotName "{safe_snapshot_name}""#)
}

/// Builds the PowerShell script that reverts `vm_id` to a previously created
/// named checkpoint, without performing the actual PowerShell invocation.
fn build_restore_script(safe_vm_id: &str, safe_snapshot_name: &str) -> String {
    format!(
        r#"Restore-VMSnapshot -VMName (Get-VM -Id "{safe_vm_id}").Name -Name "{safe_snapshot_name}" -Confirm:$false"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_build_correct_checkpoint_script() {
        let script = build_checkpoint_script("vm-1", "before-install");

        assert_eq!(
            script,
            r#"Checkpoint-VM -Id "vm-1" -SnapshotName "before-install""#
        );
    }

    #[test]
    fn should_build_correct_restore_script() {
        let script = build_restore_script("vm-1", "before-install");

        assert_eq!(
            script,
            r#"Restore-VMSnapshot -VMName (Get-VM -Id "vm-1").Name -Name "before-install" -Confirm:$false"#
        );
    }
}
