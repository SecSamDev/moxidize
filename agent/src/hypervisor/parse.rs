//! Parsing of what `virsh` prints.

use moxidize_core::api::agent::VmStatus;

/// Maps the text `virsh domstate` prints (optionally followed by `(reason)`).
pub fn libvirt_state(text: &str) -> VmStatus {
    let state = text.split('(').next().unwrap_or_default().trim();
    match state {
        "running" => VmStatus::Ready,
        "idle" | "paused" | "pmsuspended" => VmStatus::Starting,
        "shut off" | "in shutdown" | "shutdown" | "crashed" => VmStatus::Stopping,
        _ => VmStatus::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_map_every_libvirt_domstate_the_same_way_everywhere() {
        assert_eq!(libvirt_state("running"), VmStatus::Ready);
        assert_eq!(libvirt_state("idle"), VmStatus::Starting);
        assert_eq!(libvirt_state("paused"), VmStatus::Starting);
        assert_eq!(libvirt_state("pmsuspended"), VmStatus::Starting);
        assert_eq!(libvirt_state("shut off"), VmStatus::Stopping);
        assert_eq!(libvirt_state("in shutdown"), VmStatus::Stopping);
        assert_eq!(libvirt_state("crashed"), VmStatus::Stopping);
        assert_eq!(libvirt_state("running (booted)"), VmStatus::Ready);
        assert_eq!(libvirt_state(""), VmStatus::Failed);
        assert_eq!(libvirt_state("something new"), VmStatus::Failed);
    }
}
