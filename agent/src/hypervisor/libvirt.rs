use moxidize_core::api::agent::VmStatus;
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use super::Hypervisor;
use super::VmInfo;

pub struct LibvirtHypervisor {
    max_vms: u32,
}

impl LibvirtHypervisor {
    pub fn new() -> MoxidizeResult<Self> {
        #[cfg(not(target_os = "linux"))]
        return Err(MoxidizeError::Other(
            "libvirt is only available on Linux".to_string(),
        ));

        // Verify virsh is available
        #[cfg(target_os = "linux")]
        {
            let status = std::process::Command::new("virsh")
                .arg("version")
                .output()
                .map_err(|_| {
                    MoxidizeError::Other("virsh not found — install libvirt-clients".to_string())
                })?;
            if !status.status.success() {
                return Err(MoxidizeError::Other("virsh is not functional".to_string()));
            }
            Ok(Self { max_vms: 8 })
        }
    }

    fn virsh(&self, args: &[&str]) -> MoxidizeResult<String> {
        let output = std::process::Command::new("virsh")
            .args(args)
            .output()
            .map_err(|e| MoxidizeError::Other(format!("virsh error: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(MoxidizeError::Other(format!("virsh failed: {stderr}")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

impl Hypervisor for LibvirtHypervisor {
    fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>> {
        // virsh list --all --name gives one name per line
        let raw = self.virsh(&["list", "--all", "--name"])?;
        let vms = raw
            .lines()
            .filter(|l| !l.is_empty())
            .map(|name| {
                let state_raw = self.virsh(&["domstate", name]).unwrap_or_default();
                let status = match state_raw.as_str() {
                    "running" => VmStatus::Ready,
                    "idle" | "paused" | "pmsuspended" => VmStatus::Starting,
                    "shut off" | "shutdown" | "crashed" => VmStatus::Stopping,
                    _ => VmStatus::Failed,
                };
                VmInfo {
                    id: name.to_string(),
                    name: name.to_string(),
                    template_id: String::new(),
                    status,
                    ip_address: None,
                }
            })
            .collect();
        Ok(vms)
    }

    fn provision(&self, template_id: &str) -> MoxidizeResult<VmInfo> {
        // Clone from a base snapshot using virt-clone
        let new_name = format!(
            "mox-{}-{}",
            template_id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        );
        self.virsh(&["vol-clone", "--pool", "default", template_id, &new_name])?;
        self.virsh(&["start", &new_name])?;
        Ok(VmInfo {
            id: new_name.clone(),
            name: new_name,
            template_id: template_id.to_string(),
            status: VmStatus::Starting,
            ip_address: None,
        })
    }

    fn deprovision(&self, vm_id: &str) -> MoxidizeResult<()> {
        let _ = self.virsh(&["destroy", vm_id]);
        self.virsh(&["undefine", vm_id, "--remove-all-storage"])?;
        Ok(())
    }

    fn vm_status(&self, vm_id: &str) -> MoxidizeResult<VmStatus> {
        let state = self.virsh(&["domstate", vm_id])?;
        Ok(match state.as_str() {
            "running" => VmStatus::Ready,
            "idle" | "paused" => VmStatus::Starting,
            "shut off" | "shutdown" => VmStatus::Stopping,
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
        self.virsh(&build_snapshot_create_args(vm_id, snapshot_name))?;
        Ok(())
    }

    fn restore(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()> {
        self.virsh(&build_snapshot_revert_args(vm_id, snapshot_name))?;
        Ok(())
    }
}

/// Builds the `virsh snapshot-create-as` argument list for creating `snapshot_name`
/// on `vm_id`, without performing the actual `Command` invocation.
fn build_snapshot_create_args<'a>(vm_id: &'a str, snapshot_name: &'a str) -> Vec<&'a str> {
    vec!["snapshot-create-as", vm_id, snapshot_name]
}

/// Builds the `virsh snapshot-revert` argument list for reverting `vm_id`
/// to `snapshot_name`, without performing the actual `Command` invocation.
fn build_snapshot_revert_args<'a>(vm_id: &'a str, snapshot_name: &'a str) -> Vec<&'a str> {
    vec!["snapshot-revert", vm_id, snapshot_name]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_build_correct_virsh_snapshot_create_args() {
        let args = build_snapshot_create_args("vm-1", "before-install");

        assert_eq!(args, vec!["snapshot-create-as", "vm-1", "before-install"]);
    }

    #[test]
    fn should_build_correct_virsh_snapshot_revert_args() {
        let args = build_snapshot_revert_args("vm-1", "before-install");

        assert_eq!(args, vec!["snapshot-revert", "vm-1", "before-install"]);
    }
}
