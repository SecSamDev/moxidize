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

use moxidize_core::{api::agent::AppLog, common::hash_params_and_actions, err::MoxidizeResult};

use crate::{
    common::{CancellationToken, MetricCalculator, StateEffect, StopCommand},
    db::{Database, SceneExecutionState},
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
    /// Sender side of the state-effect channel. Cloned into spawned action threads.
    pub state_effects_tx: SyncSender<StateEffect>,
    state_effects_rx: Receiver<StateEffect>,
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
        let db = Database::load();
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
            state_effects_tx,
            state_effects_rx,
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
                StateEffect::RecordInstaller(name) => self.db.record_installer(name),
            }
        }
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
        self.db.record_installer(installer);
    }

    pub fn record_managed_file(&mut self, path: PathBuf) {
        self.db.record_managed_file(path);
    }

    /// Signal and clear all background threads spawned by WatchLog and metrics actions.
    /// Called when a new WebSocket connection is established so stale threads from a
    /// previous session don't keep running.
    pub fn reset_background_threads(&mut self) {
        for stopper in self.watch_handles.values() {
            stopper.store(false, Ordering::Relaxed);
        }
        self.watch_handles.clear();
        for (stopper, _) in self.service_metrics.values() {
            stopper.store(false, Ordering::Relaxed);
        }
        self.service_metrics.clear();
        for (stopper, _) in self.process_metrics.values() {
            stopper.store(false, Ordering::Relaxed);
        }
        self.process_metrics.clear();
    }
}
