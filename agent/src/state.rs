use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use moxidize_core::{
    api::agent::{AppLog, BuildResult},
    common::hash_params_and_actions,
    err::MoxidizeResult,
};

use crate::{
    common::{CancellationToken, MetricCalculator, StateEffect, StopCommand},
    db::{Database, SceneExecutionState},
    vm_worker::VmWorker,
    watchdog::ConnectionWatchdog,
};

pub const SERVER_ADDRESS: &str = env!("SERVER_ADDRESS");
pub const SERVER_PORT: &str = env!("SERVER_PORT");

/// Maximum number of simultaneously active WatchLog file-watcher threads.
pub const MAX_WATCH_HANDLES: usize = 32;
/// Maximum total number of simultaneously active metrics sampling threads
/// (service + process threads combined).
pub const MAX_METRIC_THREADS: usize = 16;

/// Save the state of the agent in the database
pub struct AgentState {
    pub db: Database,
    task_tries: u32,
    logs: Receiver<String>,
    app_logs: Receiver<AppLog>,
    app_logs_s: SyncSender<AppLog>,
    stopper: SyncSender<StopCommand>,
    log: Option<String>,
    pub watch_handles: BTreeMap<String, Arc<AtomicBool>>,
    pub service_metrics: BTreeMap<String, (Arc<AtomicBool>, Arc<Mutex<MetricCalculator>>)>,
    pub process_metrics: BTreeMap<u32, (Arc<AtomicBool>, Arc<Mutex<MetricCalculator>>)>,
    /// Result receiver for a long-running action running on a background thread.
    pub pending_action: Option<Receiver<MoxidizeResult<()>>>,
    /// Cancellation flag shared with the thread behind `pending_action`, so it
    /// can be told to stop instead of only being forgotten about.
    pending_cancel: Option<CancellationToken>,
    /// A build running on its own thread (builder role), with the flag that stops it.
    pending_build: Option<(String, Receiver<BuildResult>, CancellationToken)>,
    /// Sender side of the state-effect channel. Cloned into spawned action threads.
    pub state_effects_tx: SyncSender<StateEffect>,
    state_effects_rx: Receiver<StateEffect>,
    /// VM id reported by the last `SpawnVm` action thread, until the task result takes it.
    spawned_vm: Option<String>,
    /// Hypervisor operations and VM status reads, off the WebSocket loop.
    pub vm_worker: VmWorker,
    /// Values the running action saved, until the task result takes them.
    task_outputs: std::collections::BTreeMap<String, moxidize_core::tasks::TaskOutput>,
    /// The running action does its own retries: errors are final.
    no_retry: bool,
    /// Current task ID shared with WatchLog watcher threads for live attribution.
    /// `u32::MAX` means no active task.
    pub current_task_id: Arc<AtomicU32>,
    /// Tracks time since the last frame was read from the WS connection, so a
    /// silently-dropped connection (NAT/firewall/load-balancer) can be detected
    /// and force a reconnect instead of waiting on a socket that will never
    /// produce another byte.
    connection_watchdog: ConnectionWatchdog,
}

impl AgentState {
    pub fn new(stopper: SyncSender<StopCommand>) -> Self {
        Self::with_database(stopper, Database::load())
    }

    pub fn with_database(stopper: SyncSender<StopCommand>, db: Database) -> Self {
        let (_, logs) = sync_channel(1);
        let (app_logs_s, app_logs) = sync_channel(1024);
        let (state_effects_tx, state_effects_rx) = sync_channel(128);
        Self {
            db,
            task_tries: 0,
            logs,
            stopper,
            log: None,
            app_logs,
            app_logs_s,
            watch_handles: BTreeMap::new(),
            service_metrics: BTreeMap::new(),
            process_metrics: BTreeMap::new(),
            pending_action: None,
            pending_cancel: None,
            pending_build: None,
            state_effects_tx,
            state_effects_rx,
            spawned_vm: None,
            vm_worker: VmWorker::default(),
            task_outputs: Default::default(),
            no_retry: false,
            current_task_id: Arc::new(AtomicU32::new(u32::MAX)),
            connection_watchdog: ConnectionWatchdog::new(Instant::now()),
        }
    }

    /// Record that a frame was just read from the WS connection, resetting the
    /// staleness clock. Call this on every successful `client.read()`, even for
    /// frames that don't parse into an `AgentResponse` (e.g. Ping) — any byte
    /// arriving at all proves the connection is still alive.
    pub fn mark_connection_alive(&mut self) {
        self.connection_watchdog.mark_alive(Instant::now());
    }

    /// Reset the watchdog when a new WS connection is established, so time
    /// spent on the previous (possibly long-dead) connection doesn't carry over.
    pub fn reset_connection_watchdog(&mut self) {
        self.connection_watchdog = ConnectionWatchdog::new(Instant::now());
    }

    /// Returns true if nothing has been read from the connection for longer
    /// than `timeout`.
    pub fn connection_is_stale(&self, timeout: Duration) -> bool {
        self.connection_watchdog.is_stale(Instant::now(), timeout)
    }

    /// Spawn a closure on a background thread and register its result channel.
    /// The main loop will poll `poll_pending_action()` on each iteration. `f`
    /// receives a `CancellationToken` it should check periodically (via the
    /// shared `actions::process::run_bounded` helper for anything that spawns
    /// a child process) so `clear_pending_action` can make it stop promptly
    /// instead of only forgetting about it.
    pub fn spawn_action<F: FnOnce(CancellationToken) -> MoxidizeResult<()> + Send + 'static>(
        &mut self,
        f: F,
    ) {
        let (tx, rx) = sync_channel::<MoxidizeResult<()>>(1);
        let token = CancellationToken::new();
        let token_for_thread = token.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(token_for_thread));
        });
        self.pending_action = Some(rx);
        self.pending_cancel = Some(token);
    }

    /// Runs a build on its own thread so the WebSocket loop keeps answering pings while it
    /// runs. Only one build runs at a time: check [`Self::has_pending_build`] first.
    pub fn spawn_build<F: FnOnce(CancellationToken) -> BuildResult + Send + 'static>(
        &mut self,
        name: String,
        f: F,
    ) {
        let (tx, rx) = sync_channel::<BuildResult>(1);
        let token = CancellationToken::new();
        let token_for_thread = token.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f(token_for_thread));
        });
        self.pending_build = Some((name, rx, token));
    }

    pub fn has_pending_build(&self) -> bool {
        self.pending_build.is_some()
    }

    /// The result of the build once its thread has finished.
    pub fn poll_build(&mut self) -> Option<BuildResult> {
        let result = match &self.pending_build {
            None => return None,
            Some((name, rx, _)) => match rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => BuildResult {
                    name: name.clone(),
                    success: false,
                    error: Some("build thread ended without a result".into()),
                    artifact_url: None,
                },
            },
        };
        self.pending_build = None;
        Some(result)
    }

    /// Stops the running build, if any, and forgets it (agent shutdown).
    pub fn cancel_pending_build(&mut self) {
        if let Some((_, _, token)) = self.pending_build.take() {
            token.cancel();
        }
    }

    /// Returns true if a background action thread is currently registered.
    pub fn has_pending_action(&self) -> bool {
        self.pending_action.is_some()
    }

    /// Non-blocking poll of the pending action channel.
    /// Returns `Some(result)` when the thread has finished, `None` if still running.
    pub fn poll_pending_action(&mut self) -> Option<MoxidizeResult<()>> {
        let result = match &self.pending_action {
            None => return None,
            Some(rx) => match rx.try_recv() {
                Ok(r) => r,
                Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err(moxidize_core::err::MoxidizeError::Other(
                        "action thread disconnected before sending result".into(),
                    ))
                }
            },
        };
        self.pending_action = None;
        self.pending_cancel = None;
        Some(result)
    }

    /// Stop the current pending action, if any: signal its cancellation token
    /// so the background thread (and any child process it's waiting on) can
    /// exit promptly instead of running until its own internal bound elapses,
    /// then forget the action (e.g. on task timeout or agent shutdown).
    pub fn clear_pending_action(&mut self) {
        if let Some(token) = self.pending_cancel.take() {
            token.cancel();
        }
        self.pending_action = None;
    }

    /// Drain state effects sent from background action threads and apply them to `db`.
    pub fn drain_state_effects(&mut self) {
        while let Ok(effect) = self.state_effects_rx.try_recv() {
            match effect {
                StateEffect::RecordManagedFile(path) => self.db.record_managed_file(path),
                StateEffect::RecordInstaller(tracked) => self.db.record_installer(tracked),
                StateEffect::RecordUpgrade(tracked, replaces) => {
                    self.db.record_upgrade(tracked, &replaces)
                }
                StateEffect::RecordSpawnedVm(vm_id) => self.spawned_vm = Some(vm_id),
                StateEffect::RecordDisruption(d) => self.db.record_disruption(d),
                StateEffect::ClearDisruption(d) => self.db.clear_disruption(&d),
                StateEffect::RecordOutputs(o) => self.task_outputs.extend(o),
            }
        }
    }

    /// Hands over the values the finished action saved, once.
    pub fn take_task_outputs(
        &mut self,
    ) -> std::collections::BTreeMap<String, moxidize_core::tasks::TaskOutput> {
        std::mem::take(&mut self.task_outputs)
    }
    /// Declares that the running action handles its own retries.
    pub fn set_no_retry(&mut self) {
        self.no_retry = true;
    }
    pub fn no_retry(&self) -> bool {
        self.no_retry
    }

    /// Hands over the VM id a finished `SpawnVm` action reported, once.
    pub fn take_spawned_vm(&mut self) -> Option<String> {
        self.spawned_vm.take()
    }
    pub fn set_log_receiver(&mut self, logs: Receiver<String>) {
        self.logs = logs;
    }
    pub fn try_recv_log(&mut self) -> Option<String> {
        loop {
            let log = self.logs.try_recv().ok()?;
            if self.log.is_none() && log.contains("\n") {
                return Some(log);
            }
            if self.log.is_none() {
                self.log = Some(log);
                continue;
            }
            let slog = self.log.as_mut()?;
            slog.push_str(&log);
            if slog.contains("\n") {
                let mut tk = None;
                std::mem::swap(&mut self.log, &mut tk);
                return tk;
            }
        }
    }
    pub fn try_recv_app_log(&mut self) -> Option<AppLog> {
        self.app_logs.try_recv().ok()
    }
    pub fn app_log_sender(&mut self) -> SyncSender<AppLog> {
        self.app_logs_s.clone()
    }

    pub fn increase_task_try(&mut self) -> u32 {
        self.task_tries += 1;
        self.task_tries
    }

    /// Makes `task` the current one (or none) and gives it a fresh retry budget, so
    /// the transient errors of earlier tasks do not count against it.
    pub fn start_task(&mut self, task: Option<moxidize_core::tasks::AgentTask>) {
        self.task_tries = 0;
        self.no_retry = false;
        self.task_outputs.clear();
        self.db.set_current_task(task);
    }

    pub fn signal_shutdown(&self, signal: StopCommand) {
        let _ = self.stopper.send(signal);
    }
    pub fn state_hash(&self) -> u64 {
        hash_params_and_actions(&self.db.parameters, &self.db.commands, &self.db.g_variables)
    }

    pub fn has_active_scene_execution(&self) -> bool {
        self.db.has_active_scene_execution()
    }

    pub fn should_cleanup_before_task(&self, task: &moxidize_core::tasks::AgentTask) -> bool {
        self.db.should_cleanup_before_task(task)
    }

    pub fn begin_scene_for_task(&mut self, task: &moxidize_core::tasks::AgentTask) {
        self.db.begin_scene_for_task(task);
    }

    pub fn take_scene_execution(&mut self) -> Option<SceneExecutionState> {
        self.db.take_scene_execution()
    }

    pub fn record_installer(&mut self, installer: String) {
        self.db.record_installer(installer.as_str().into());
    }

    pub fn record_managed_file(&mut self, path: PathBuf) {
        self.db.record_managed_file(path);
    }

    /// Signal and clear the background threads spawned by WatchLog actions.
    /// Called when a new WebSocket connection is established so stale threads from a
    /// previous session don't keep running.
    pub fn reset_background_threads(&mut self) {
        for stopper in self.watch_handles.values() {
            stopper.store(false, Ordering::Relaxed);
        }
        self.watch_handles.clear();
        // Metrics threads are not reset: they read the local machine and keep their
        // samples in the agent, so a dropped connection does not invalidate them. Wiping
        // them would let the later `Stop...` find nothing and pass without checking.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_keep_metrics_threads_when_the_connection_is_reset() {
        let mut state = AgentState::new(sync_channel(1).0);
        let flag = Arc::new(AtomicBool::new(true));
        state.process_metrics.insert(
            7,
            (flag.clone(), Arc::new(Mutex::new(MetricCalculator::new()))),
        );
        state.watch_handles.insert("log".into(), flag.clone());

        state.reset_background_threads();

        assert!(
            state.process_metrics.contains_key(&7),
            "metrics survive a reconnect"
        );
        assert!(
            state.watch_handles.is_empty(),
            "log watchers are still reset"
        );
    }

    #[test]
    fn should_hand_over_a_finished_build_once_and_allow_the_next() {
        let mut state = AgentState::new(sync_channel(1).0);
        state.spawn_build("b1".into(), |_token| BuildResult {
            name: "b1".into(),
            success: true,
            ..Default::default()
        });
        assert!(state.has_pending_build());
        let mut result = None;
        for _ in 0..200 {
            result = state.poll_build();
            if result.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(result.expect("the build finished").success);
        assert!(!state.has_pending_build());
        assert!(state.poll_build().is_none());
    }

    #[test]
    fn should_hand_over_spawned_vm_id_once_after_draining_effects() {
        let mut state = AgentState::new(sync_channel(1).0);
        state
            .state_effects_tx
            .send(StateEffect::RecordSpawnedVm("vm-1".into()))
            .unwrap();

        state.drain_state_effects();

        assert_eq!(state.take_spawned_vm().as_deref(), Some("vm-1"));
        assert_eq!(state.take_spawned_vm(), None);
    }

    #[test]
    fn should_reset_task_tries_when_a_new_task_is_started() {
        let dir = std::env::temp_dir().join(format!("mox-agent-tries-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let database = Database::load_from(&dir.join("state.db"));
        let mut state = AgentState::with_database(sync_channel(1).0, database);
        for _ in 0..10 {
            state.increase_task_try();
        }

        state.start_task(Some(moxidize_core::tasks::AgentTask::default()));

        assert_eq!(state.increase_task_try(), 1);
    }
}
