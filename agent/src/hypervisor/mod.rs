use moxidize_core::api::agent::{ActiveVm, VmStatus};
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

pub mod hyperv;
pub mod libvirt;

#[derive(Clone, Debug)]
pub struct VmInfo {
    pub id: String,
    pub name: String,
    pub template_id: String,
    pub status: VmStatus,
    pub ip_address: Option<String>,
}

pub trait Hypervisor: Send + Sync {
    fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>>;
    fn provision(&self, template_id: &str) -> MoxidizeResult<VmInfo>;
    fn deprovision(&self, vm_id: &str) -> MoxidizeResult<()>;
    fn vm_status(&self, vm_id: &str) -> MoxidizeResult<VmStatus>;
    fn available_capacity(&self) -> u32;
    fn max_capacity(&self) -> u32;
    /// Creates a named snapshot of the VM's current state.
    fn snapshot(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()>;
    /// Reverts the VM to a previously created named snapshot.
    fn restore(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()>;
}

impl From<VmInfo> for ActiveVm {
    fn from(info: VmInfo) -> Self {
        ActiveVm {
            vm_id: info.id,
            template_id: info.template_id,
            agent_id: None,
            status: info.status,
        }
    }
}

pub fn detect_hypervisor() -> MoxidizeResult<Box<dyn Hypervisor>> {
    #[cfg(target_os = "windows")]
    {
        return Ok(Box::new(hyperv::HyperVHypervisor::new()?));
    }
    #[cfg(target_os = "linux")]
    {
        return Ok(Box::new(libvirt::LibvirtHypervisor::new()?));
    }
    #[allow(unreachable_code)]
    Err(MoxidizeError::Other(
        "No supported hypervisor on this platform".to_string(),
    ))
}
