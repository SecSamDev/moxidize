//! Runs hypervisor operations and status reads on worker threads, so stopping or
//! removing a VM (seconds to minutes) never freezes the WebSocket loop: heartbeats,
//! task polling and cancellation keep running. A finished operation queues a fresh
//! `VmStatus` report, which the loop sends when it next looks.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use moxidize_core::{
    api::agent::{ActiveVm, VmStatusReport},
    err::MoxidizeResult,
};

use crate::{common::CancellationToken, hypervisor::Hypervisor};

#[derive(Default)]
pub struct VmWorker {
    /// The report waiting to be sent; handed out once.
    unsent: Arc<Mutex<Option<VmStatusReport>>>,
    /// Held while an operation runs: operations queue behind each other, so two never
    /// act on the hypervisor at once.
    operations: Arc<Mutex<()>>,
    refreshing: Arc<AtomicBool>,
    /// Stops running operations (agent shutdown).
    cancel: CancellationToken,
}

impl VmWorker {
    /// Runs `op` on its own thread, after any operation already running, and queues a
    /// status report once it ends. A failure is logged as `what` failing.
    pub fn spawn_operation<F>(&self, hv: Arc<dyn Hypervisor>, what: impl Into<String>, op: F)
    where
        F: FnOnce(&dyn Hypervisor, &CancellationToken) -> MoxidizeResult<()> + Send + 'static,
    {
        let what = what.into();
        let operations = self.operations.clone();
        let unsent = self.unsent.clone();
        let token = self.cancel.clone();
        std::thread::spawn(move || {
            let _turn = operations.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = op(hv.as_ref(), &token) {
                log::warn!("{what} failed: {e}");
            }
            publish(&unsent, build_report(hv.as_ref()));
        });
    }

    /// Reads the VM list on a worker thread and queues it as a report, unless a read
    /// is already running.
    pub fn request_refresh(&self, hv: Arc<dyn Hypervisor>) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let refreshing = self.refreshing.clone();
        let unsent = self.unsent.clone();
        std::thread::spawn(move || {
            publish(&unsent, build_report(hv.as_ref()));
            refreshing.store(false, Ordering::Release);
        });
    }

    /// Queues a report that was not read from a hypervisor (none is available).
    pub fn queue_report(&self, report: VmStatusReport) {
        publish(&self.unsent, report);
    }

    pub fn take_unsent_report(&self) -> Option<VmStatusReport> {
        self.unsent.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Tells running operations to stop (agent shutdown).
    pub fn cancel_all(&self) {
        self.cancel.cancel();
    }
}

fn publish(unsent: &Mutex<Option<VmStatusReport>>, report: VmStatusReport) {
    *unsent.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
}

fn build_report(hv: &dyn Hypervisor) -> VmStatusReport {
    VmStatusReport {
        active_vms: hv
            .list_vms()
            .unwrap_or_default()
            .into_iter()
            .map(ActiveVm::from)
            .collect(),
        max_capacity: hv.max_capacity(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hypervisor::{Hypervisor, VmInfo};
    use moxidize_core::{
        api::agent::VmStatus,
        err::{MoxidizeError, MoxidizeResult},
    };
    use std::sync::mpsc::{channel, Receiver};
    use std::time::{Duration, Instant};

    /// A hypervisor whose `deprovision` waits until the test releases it.
    struct BlockedHypervisor {
        release: Mutex<Receiver<()>>,
    }

    impl Hypervisor for BlockedHypervisor {
        fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>> {
            Ok(vec![VmInfo {
                id: "mox-a".into(),
                name: "mox-a".into(),
                template_id: "t".into(),
                status: VmStatus::Ready,
                ip_address: None,
            }])
        }
        fn provision(&self, _: &str, _: &CancellationToken) -> MoxidizeResult<VmInfo> {
            Err(MoxidizeError::Other("not used".into()))
        }
        fn deprovision(&self, _: &str, _: &CancellationToken) -> MoxidizeResult<()> {
            let _ = self.release.lock().unwrap().recv();
            Ok(())
        }
        fn vm_status(&self, _: &str) -> MoxidizeResult<VmStatus> {
            Ok(VmStatus::Ready)
        }
        fn available_capacity(&self) -> u32 {
            7
        }
        fn max_capacity(&self) -> u32 {
            8
        }
        fn snapshot(&self, _: &str, _: &str, _: &CancellationToken) -> MoxidizeResult<()> {
            Ok(())
        }
        fn restore(&self, _: &str, _: &str, _: &CancellationToken) -> MoxidizeResult<()> {
            Ok(())
        }
    }

    #[test]
    fn should_not_block_the_loop_while_a_vm_is_being_deprovisioned() {
        let (release, blocked) = channel();
        let hv: Arc<dyn Hypervisor> = Arc::new(BlockedHypervisor {
            release: Mutex::new(blocked),
        });
        let worker = VmWorker::default();

        let started = Instant::now();
        worker.spawn_operation(hv, "deprovision mox-a", |hv, token| {
            hv.deprovision("mox-a", token)
        });

        assert!(
            started.elapsed() < Duration::from_millis(500),
            "handing the operation over blocked the loop"
        );
        assert!(worker.take_unsent_report().is_none());

        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let report = loop {
            if let Some(report) = worker.take_unsent_report() {
                break report;
            }
            assert!(Instant::now() < deadline, "no status report was queued");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(report.max_capacity, 8);
        assert_eq!(report.active_vms.len(), 1);
        assert!(
            worker.take_unsent_report().is_none(),
            "a report is handed out once"
        );
    }
}
