use moxidize_core::api::agent::VmStatus;
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use super::parse::libvirt_state;
use super::runner::ToolRunner;
use super::VmInfo;
use super::{ensure_managed, is_managed, validate_template_id, Hypervisor, MANAGED_PREFIX};
use crate::common::CancellationToken;

pub struct LibvirtHypervisor {
    max_vms: u32,
    runner: ToolRunner,
    cloner: ToolRunner,
}

impl LibvirtHypervisor {
    pub fn new() -> MoxidizeResult<Self> {
        #[cfg(not(target_os = "linux"))]
        return Err(MoxidizeError::Other(
            "libvirt is only available on Linux".to_string(),
        ));

        #[cfg(target_os = "linux")]
        {
            let hypervisor = Self {
                max_vms: super::configured_max_vms(),
                ..Self::with_runners(ToolRunner::virsh(), ToolRunner::virt_clone())
            };
            hypervisor
                .virsh(&["version"], &CancellationToken::new())
                .map_err(|e| MoxidizeError::Other(format!("virsh is not functional: {e}")))?;
            Ok(hypervisor)
        }
    }

    fn with_runners(runner: ToolRunner, cloner: ToolRunner) -> Self {
        Self {
            max_vms: super::DEFAULT_MAX_VMS,
            runner,
            cloner,
        }
    }

    /// Removes a clone that could not be started, with its disks. Uses a fresh token:
    /// the one that stopped the provision must not also stop the cleanup.
    fn remove_clone(&self, name: &str) {
        let removed = self.virsh(
            &["undefine", name, "--remove-all-storage"],
            &CancellationToken::new(),
        );
        if let Err(e) = removed {
            log::warn!("Could not remove the half-created VM {name}: {e}");
        }
    }

    fn virsh(&self, args: &[&str], token: &CancellationToken) -> MoxidizeResult<String> {
        self.runner.run(args, token)
    }
}

impl Hypervisor for LibvirtHypervisor {
    fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>> {
        let token = CancellationToken::new();
        // virsh list --all --name gives one name per line
        let raw = self.virsh(&["list", "--all", "--name"], &token)?;
        let vms = raw
            .lines()
            .filter(|l| is_managed(l))
            .map(|name| {
                let state_raw = self.virsh(&["domstate", name], &token).unwrap_or_default();
                let status = libvirt_state(&state_raw);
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

    fn provision(&self, template_id: &str, token: &CancellationToken) -> MoxidizeResult<VmInfo> {
        validate_template_id(template_id)?;
        let name = clone_name(template_id);
        // `--opt=value` keeps a value from ever being read as another option.
        self.cloner.run(
            &[
                &format!("--original={template_id}"),
                &format!("--name={name}"),
                "--auto-clone",
            ],
            token,
        )?;
        if let Err(e) = self.virsh(&["start", &name], token) {
            self.remove_clone(&name);
            return Err(e);
        }
        Ok(VmInfo {
            id: name.clone(),
            name,
            template_id: template_id.to_string(),
            status: VmStatus::Starting,
            ip_address: None,
        })
    }

    fn deprovision(&self, vm_id: &str, token: &CancellationToken) -> MoxidizeResult<()> {
        ensure_managed(vm_id)?;
        let _ = self.virsh(&["destroy", vm_id], token);
        self.virsh(&["undefine", vm_id, "--remove-all-storage"], token)?;
        Ok(())
    }

    fn vm_status(&self, vm_id: &str) -> MoxidizeResult<VmStatus> {
        let state = self.virsh(&["domstate", vm_id], &CancellationToken::new())?;
        Ok(libvirt_state(&state))
    }

    fn available_capacity(&self) -> u32 {
        let vms = self.list_vms().unwrap_or_default();
        self.max_vms.saturating_sub(vms.len() as u32)
    }

    fn max_capacity(&self) -> u32 {
        self.max_vms
    }

    fn snapshot(
        &self,
        vm_id: &str,
        snapshot_name: &str,
        token: &CancellationToken,
    ) -> MoxidizeResult<()> {
        ensure_managed(vm_id)?;
        self.virsh(&build_snapshot_create_args(vm_id, snapshot_name), token)?;
        Ok(())
    }

    fn restore(
        &self,
        vm_id: &str,
        snapshot_name: &str,
        token: &CancellationToken,
    ) -> MoxidizeResult<()> {
        ensure_managed(vm_id)?;
        self.virsh(&build_snapshot_revert_args(vm_id, snapshot_name), token)?;
        Ok(())
    }
}

/// `mox-<template, shortened>-<8 random hex>`: unique even for two provisions in the
/// same second, and short enough for any domain name limit.
fn clone_name(template_id: &str) -> String {
    let short: String = template_id.chars().take(20).collect();
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("{MANAGED_PREFIX}{short}-{}", &id[..8])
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

#[cfg(all(test, target_os = "linux"))]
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

    use crate::hypervisor::runner::test_support::stub;
    use std::time::Duration;

    /// A libvirt backend over stub `virsh` and `virt-clone` tools that log every call
    /// (`<tool> <args>`) to the returned file. `virsh` lists one managed and one
    /// foreign domain; `virsh_extra` and `clone_body` add behaviour per test.
    fn hypervisor_with(
        name: &str,
        virsh_extra: &str,
        clone_body: &str,
    ) -> (LibvirtHypervisor, std::path::PathBuf) {
        let log = std::env::temp_dir().join(format!("mox-virsh-{}-{name}.log", std::process::id()));
        let _ = std::fs::remove_file(&log);
        let virsh = format!(
            "echo \"virsh $@\" >> {}\ncase \"$1\" in\n  list) printf 'mox-a\\ncustomer-db\\n';;\n  domstate) echo running;;\n  {virsh_extra}\nesac",
            log.display()
        );
        let clone = format!("echo \"virt-clone $@\" >> {}\n{clone_body}", log.display());
        let timeout = Duration::from_secs(10);
        let hypervisor = LibvirtHypervisor::with_runners(
            ToolRunner::with_program(stub(&format!("{name}-virsh"), &virsh), timeout),
            ToolRunner::with_program(stub(&format!("{name}-clone"), &clone), timeout),
        );
        (hypervisor, log)
    }

    fn hypervisor(name: &str) -> (LibvirtHypervisor, std::path::PathBuf) {
        hypervisor_with(name, "nomatch) :;;", "exit 0")
    }

    fn calls(log: &std::path::Path) -> String {
        std::fs::read_to_string(log).unwrap_or_default()
    }

    #[test]
    fn should_refuse_to_deprovision_a_vm_the_agent_did_not_create() {
        let (hv, log) = hypervisor("foreign");

        let result = hv.deprovision("customer-db", &CancellationToken::new());

        assert!(result.is_err());
        let seen = calls(&log);
        assert!(
            !seen.contains("destroy") && !seen.contains("undefine"),
            "{seen}"
        );
        let listed: Vec<String> = hv.list_vms().unwrap().into_iter().map(|v| v.id).collect();
        assert_eq!(listed, vec!["mox-a".to_string()]);
        assert_eq!(hv.available_capacity(), 7);
    }

    #[test]
    fn should_remove_the_clone_when_starting_it_fails() {
        let (hv, log) = hypervisor_with("start-fails", "start) echo boom >&2; exit 1;;", "exit 0");

        let result = hv.provision("tpl-base", &CancellationToken::new());

        assert!(result.unwrap_err().to_string().contains("boom"));
        let seen = calls(&log);
        let clone_line = seen
            .lines()
            .find(|l| l.starts_with("virt-clone"))
            .expect(&seen);
        let name = clone_line
            .split_whitespace()
            .find_map(|a| a.strip_prefix("--name="))
            .expect(clone_line);
        assert!(name.starts_with("mox-tpl-base-"), "{name}");
        assert!(
            seen.contains(&format!("virsh undefine {name} --remove-all-storage")),
            "{seen}"
        );
    }

    #[test]
    fn should_give_two_clones_made_in_the_same_second_different_names() {
        let (hv, _log) = hypervisor("unique");
        let token = CancellationToken::new();

        let first = hv.provision("tpl-base", &token).unwrap();
        let second = hv.provision("tpl-base", &token).unwrap();

        assert_ne!(first.id, second.id);
        assert_eq!(first.id, first.name);
        assert_eq!(first.template_id, "tpl-base");
    }

    #[test]
    fn should_reject_a_template_id_that_could_inject_an_option_before_running_anything() {
        let (hv, log) = hypervisor("inject");
        for bad in ["-evil", "--original=x", "a b", "a;b", "", "tpl/../x"] {
            assert!(
                hv.provision(bad, &CancellationToken::new()).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(calls(&log), "");
    }

    /// Removes the clones a real-host test made, even when an assertion fails.
    struct Cleanup<'a>(&'a LibvirtHypervisor, Vec<String>);

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for name in &self.1 {
                let _ = self.0.deprovision(name, &CancellationToken::new());
            }
        }
    }

    /// Needs a real libvirt (`qemu:///system` reachable by this user) with a template
    /// domain named by `MOXIDIZE_TEST_LIBVIRT_TEMPLATE` (default `tpl-empty`), shut off.
    /// Run: `cargo test -p moxidize-agent -- --ignored real_libvirt`
    #[test]
    #[ignore = "needs a real libvirt host and a template domain"]
    fn real_libvirt_should_clone_start_list_and_remove_only_its_own_vms() {
        let template = std::env::var("MOXIDIZE_TEST_LIBVIRT_TEMPLATE")
            .unwrap_or_else(|_| "tpl-empty".to_string());
        let hv = LibvirtHypervisor::new().expect("libvirt must be reachable");
        let token = CancellationToken::new();
        let mut cleanup = Cleanup(&hv, Vec::new());

        let first = hv.provision(&template, &token).unwrap();
        cleanup.1.push(first.id.clone());
        let second = hv.provision(&template, &token).unwrap();
        cleanup.1.push(second.id.clone());
        assert_ne!(first.id, second.id);

        let listed = hv.list_vms().unwrap();
        for vm in [&first, &second] {
            let seen = listed.iter().find(|l| l.id == vm.id).expect(&vm.id);
            assert_eq!(seen.status, VmStatus::Ready, "{}", vm.id);
            assert_eq!(hv.vm_status(&vm.id).unwrap(), VmStatus::Ready);
        }
        assert!(
            listed.iter().all(|l| l.id.starts_with("mox-")),
            "a foreign domain was listed: {listed:?}"
        );
        let before = hv.available_capacity();
        assert!(hv.deprovision(&template, &token).is_err());
        assert_eq!(hv.available_capacity(), before);
        assert!(
            hv.virsh(&["dominfo", &template], &token).is_ok(),
            "the template is untouched"
        );

        hv.deprovision(&first.id, &token).unwrap();
        cleanup.1.retain(|n| n != &first.id);
        let after: Vec<String> = hv.list_vms().unwrap().into_iter().map(|v| v.id).collect();
        assert!(
            !after.contains(&first.id) && after.contains(&second.id),
            "{after:?}"
        );
        assert_eq!(hv.available_capacity(), before + 1);
    }

    /// Run only while `libvirtd` is frozen (`sudo pkill -STOP -x libvirtd`, then
    /// `sudo pkill -CONT -x libvirtd`): a real `virsh` blocks on the dead daemon and the
    /// runner must stop it at its bound instead of hanging the caller.
    /// Run: `cargo test -p moxidize-agent -- --ignored real_libvirt_should_time_out`
    #[test]
    #[ignore = "needs a real libvirt host whose daemon is frozen"]
    fn real_libvirt_should_time_out_when_the_daemon_hangs() {
        let runner = ToolRunner::with_program("virsh", Duration::from_secs(3));
        let started = std::time::Instant::now();

        let result = runner.run(
            &["-c", "qemu:///system", "list", "--all"],
            &CancellationToken::new(),
        );

        assert!(result.is_err(), "the daemon answered; it was not frozen");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
    }
}
