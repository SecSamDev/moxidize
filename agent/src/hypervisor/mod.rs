//! The VM hypervisor backends. libvirt is the only one: a Windows agent has none and
//! spawns VMs with its `AGENT_VM_SPAWN_COMMANDS`, so everything here is unused there.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use moxidize_core::api::agent::{ActiveVm, VmStatus};
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::common::CancellationToken;

pub mod libvirt;
pub mod parse;
pub mod runner;

/// How many VMs one agent may hold unless `AGENT_VM_MAX` says otherwise.
pub const DEFAULT_MAX_VMS: u32 = 8;

const MAX_VMS_ENV: &str = "AGENT_VM_MAX";

/// The capacity from the environment value: a positive whole number, otherwise the
/// default.
fn parse_max_vms(value: Option<&str>) -> u32 {
    match value.map(str::trim) {
        None => DEFAULT_MAX_VMS,
        Some(text) => match text.parse::<u32>() {
            Ok(n) if n > 0 => n,
            _ => {
                log::warn!(
                    "{MAX_VMS_ENV}='{text}' is not a positive whole number: using {DEFAULT_MAX_VMS}"
                );
                DEFAULT_MAX_VMS
            }
        },
    }
}

/// The agent's VM capacity (`AGENT_VM_MAX`, default 8).
pub fn configured_max_vms() -> u32 {
    parse_max_vms(std::env::var(MAX_VMS_ENV).ok().as_deref())
}

/// Name prefix of every VM the agent creates; it only manages VMs that carry it.
pub const MANAGED_PREFIX: &str = "mox-";

pub fn is_managed(name: &str) -> bool {
    name.starts_with(MANAGED_PREFIX)
}

/// Refuses a VM the agent did not create, so a wrong or forged id cannot touch a
/// machine (and its disks) that belongs to someone else.
pub fn ensure_managed(name: &str) -> MoxidizeResult<()> {
    if is_managed(name) {
        Ok(())
    } else {
        Err(MoxidizeError::Other(format!(
            "Refusing to manage VM '{name}': it was not created by this agent"
        )))
    }
}

/// A template id becomes a VM name, a `virt-clone` value or a path segment: only plain name
/// characters, and never a leading `-`.
fn validate_template_id(template_id: &str) -> MoxidizeResult<()> {
    let plain = template_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if template_id.is_empty()
        || template_id.len() > 64
        || template_id.starts_with(['-', '.'])
        || !plain
    {
        return Err(MoxidizeError::Other(format!(
            "Invalid template id '{template_id}': use letters, digits, '.', '_' and '-' (at most 64, not starting with '-' or '.')"
        )));
    }
    Ok(())
}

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
    fn provision(&self, template_id: &str, token: &CancellationToken) -> MoxidizeResult<VmInfo>;
    fn deprovision(&self, vm_id: &str, token: &CancellationToken) -> MoxidizeResult<()>;
    fn vm_status(&self, vm_id: &str) -> MoxidizeResult<VmStatus>;
    fn available_capacity(&self) -> u32;
    fn max_capacity(&self) -> u32;
    /// Creates a named snapshot of the VM's current state.
    fn snapshot(
        &self,
        vm_id: &str,
        snapshot_name: &str,
        token: &CancellationToken,
    ) -> MoxidizeResult<()>;
    /// Reverts the VM to a previously created named snapshot.
    fn restore(
        &self,
        vm_id: &str,
        snapshot_name: &str,
        token: &CancellationToken,
    ) -> MoxidizeResult<()>;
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

/// How long a failed probe is trusted before the host is probed again.
const REPROBE_AFTER: Duration = Duration::from_secs(60);

/// Remembers the result of a probe: a success for good, a failure for `retry_after`.
/// The probe runs while the lock is held, so concurrent callers share one probe.
struct ProbeCache<T> {
    retry_after: Duration,
    last: Mutex<Option<Result<T, (Instant, String)>>>,
}

impl<T: Clone> ProbeCache<T> {
    const fn new(retry_after: Duration) -> Self {
        Self {
            retry_after,
            last: Mutex::new(None),
        }
    }

    fn get(&self, probe: impl FnOnce() -> MoxidizeResult<T>) -> MoxidizeResult<T> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        match &*last {
            Some(Ok(found)) => return Ok(found.clone()),
            Some(Err((at, error))) if at.elapsed() < self.retry_after => {
                return Err(MoxidizeError::Other(error.clone()))
            }
            _ => {}
        }
        let result = probe();
        *last = Some(match &result {
            Ok(found) => Ok(found.clone()),
            Err(e) => Err((Instant::now(), e.to_string())),
        });
        result
    }
}

fn probe_hypervisor() -> MoxidizeResult<Arc<dyn Hypervisor>> {
    #[cfg(target_os = "linux")]
    {
        return Ok(Arc::new(libvirt::LibvirtHypervisor::new()?));
    }
    #[allow(unreachable_code)]
    Err(MoxidizeError::Other(
        "No supported hypervisor on this platform".to_string(),
    ))
}

/// The hypervisor this host really has, probed once (a missing one is probed again
/// after a minute). An `Err` means the agent should use its spawn-command fallback.
pub fn detect_hypervisor() -> MoxidizeResult<Arc<dyn Hypervisor>> {
    static DETECTED: ProbeCache<Arc<dyn Hypervisor>> = ProbeCache::new(REPROBE_AFTER);
    DETECTED.get(probe_hypervisor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn should_probe_once_after_a_success_and_again_after_a_failure_expires() {
        let calls = Cell::new(0);
        let found = ProbeCache::new(Duration::from_secs(3600));
        for _ in 0..3 {
            let got = found.get(|| {
                calls.set(calls.get() + 1);
                Ok(7)
            });
            assert_eq!(got.unwrap(), 7);
        }
        assert_eq!(calls.get(), 1);

        let calls = Cell::new(0);
        let absent: ProbeCache<u8> = ProbeCache::new(Duration::from_secs(3600));
        for _ in 0..3 {
            let got = absent.get(|| {
                calls.set(calls.get() + 1);
                Err(MoxidizeError::Other("no hypervisor".into()))
            });
            assert!(got.unwrap_err().to_string().contains("no hypervisor"));
        }
        assert_eq!(calls.get(), 1, "a fresh failure is not probed again");

        let expired: ProbeCache<u8> = ProbeCache::new(Duration::ZERO);
        let calls = Cell::new(0);
        for _ in 0..2 {
            let _ = expired.get(|| {
                calls.set(calls.get() + 1);
                Err(MoxidizeError::Other("no hypervisor".into()))
            });
        }
        assert_eq!(calls.get(), 2, "an expired failure is probed again");
    }

    #[test]
    fn should_default_max_vms_to_eight_and_read_the_configured_value() {
        assert_eq!(parse_max_vms(None), 8);
        assert_eq!(parse_max_vms(Some("4")), 4);
        assert_eq!(parse_max_vms(Some(" 12 ")), 12);
        // Anything that is not a positive whole number is ignored, not guessed at.
        for bad in ["", "0", "-1", "abc", "2.5", "99999999999"] {
            assert_eq!(parse_max_vms(Some(bad)), 8, "{bad:?}");
        }
    }
}
