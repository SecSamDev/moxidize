//! A pool of snapshot VMs for `requires_fresh_machine` scenes.
//!
//! Each VM of the allowlist keeps a moxidize agent that is enrolled in its snapshot.
//! Leasing a VM for a scene rolls it back to that snapshot and starts it; the scene's
//! tasks then go to its agent once it reconnects, and the VM is stopped when the
//! scene is over. The hypervisor is reached only through [`VmBackend`].
//!
//! A lease is per *binding* (`AgentTask::binding_key`): every phase and preparation
//! task of a scene shares one, so a scene gets one VM however many phases it has; a
//! `Broadcast` scene is expanded into one binding per target VM. A lease goes
//! `Resetting` (rollback and start) → `WaitingAgent` (the VM boots, its agent
//! reconnects) → `Bound` (the scene's tasks go to that agent and to no other) →
//! `Releasing` (the VM is stopped) → gone.
//!
//! The decisions are pure: [`plan`] reads the database, [`apply`] records a decision or
//! the outcome of a hypervisor call. [`PoolDriver`] runs them every few seconds and
//! never holds the database lock while it waits for the hypervisor. Leases live in
//! the database, so a server restart picks them up again ([`recover`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moxidize_core::{api::agent::ConnectAgent, scenario::LaboratoryAgentSlot, tasks::AgentTask};
use serde::{Deserialize, Serialize};

pub use crate::config::{PoolVm, VmPoolConfig as PoolConfig};
use crate::{
    repository::memory::{ActiveRun, Database, RunState},
    services::production::{
        fail_binding_tasks, has_task_result, is_server_action, matches_task_requirements,
    },
    services::progress::Cursors,
};

pub mod proxmox;

/// How often the driver looks at the leases.
const TICK: Duration = Duration::from_secs(5);
/// Longest wait between two attempts to stop a VM that would not stop.
const MAX_STOP_BACKOFF_MS: i64 = 5 * 60 * 1_000;

/// What went wrong talking to the hypervisor. The message never carries credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendError(pub String);

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackendError {}

/// The hypervisor operations the pool needs.
#[async_trait]
pub trait VmBackend: Send + Sync {
    /// Stops the VM if it runs, rolls it back to `snapshot` and starts it.
    async fn reset_and_start(&self, vmid: u32, snapshot: &str) -> Result<(), BackendError>;
    /// Stops the VM. It is rolled back again before its next lease.
    async fn stop(&self, vmid: u32) -> Result<(), BackendError>;
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum LeaseState {
    /// The VM is being rolled back and started.
    #[default]
    Resetting,
    /// The VM is up; its agent has not reconnected yet.
    WaitingAgent,
    /// The agent is back: the binding's tasks go to it.
    Bound,
    /// The VM is being stopped; the lease ends when it is.
    Releasing,
}

/// One VM leased to one binding of one run. Persisted in `Database::vm_leases`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmLease {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub binding_key: String,
    #[serde(default)]
    pub scene_id: u32,
    /// The agent the binding's tasks go to, once known.
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub state: LeaseState,
    /// When the current step times out (ms); for `Releasing`, when to try the stop
    /// again. 0: no deadline.
    #[serde(default)]
    pub deadline: i64,
    /// When the lease entered its current state (ms).
    #[serde(default)]
    pub since: i64,
    /// Why the lease is being released.
    #[serde(default)]
    pub reason: String,
    /// Failed attempts to stop the VM.
    #[serde(default)]
    pub stop_attempts: u32,
    /// When the lease was taken (ms), for `PoolConfig::max_lease`. 0: unknown.
    #[serde(default)]
    pub acquired_at: i64,
    /// Agent ids that registered with the VM's hostname while the lease's agent was
    /// connected. They never get the lease.
    #[serde(default)]
    pub rivals: BTreeSet<String>,
}

impl VmLease {
    /// Whether the lease still holds its binding (anything but `Releasing`).
    pub fn is_live(&self) -> bool {
        self.state != LeaseState::Releasing
    }
}

/// What [`plan`] decided. [`apply`] records it; [`Decision::backend_op`] is the
/// hypervisor call that follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Lease `vmid` for the binding, then roll it back and start it.
    Acquire {
        vmid: u32,
        run_id: String,
        binding_key: String,
        scene_id: u32,
    },
    /// Roll back and start again a lease left `Resetting` (a server restart).
    Reset { vmid: u32 },
    /// The lease is over: stop the VM, then drop the lease.
    Release { vmid: u32, reason: String },
    /// The lease failed: fail the binding's open tasks, then stop the VM.
    Fail { vmid: u32, message: String },
    /// No VM of the pool can run this binding's tasks: fail them.
    Unmatchable {
        run_id: String,
        binding_key: String,
        message: String,
    },
    /// The VM left the allowlist: drop its lease without touching it.
    Forget { vmid: u32 },
    /// The bound agent is gone and the VM is connected under another agent id (it
    /// re-enrolled while its old connection was still open): move the lease to it.
    Rebind { vmid: u32, agent_id: String },
}

/// A hypervisor call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendOp {
    Reset(u32),
    Stop(u32),
}

impl BackendOp {
    pub fn vmid(&self) -> u32 {
        match self {
            BackendOp::Reset(v) | BackendOp::Stop(v) => *v,
        }
    }
}

impl Decision {
    pub fn backend_op(&self) -> Option<BackendOp> {
        match self {
            Decision::Acquire { vmid, .. } | Decision::Reset { vmid } => {
                Some(BackendOp::Reset(*vmid))
            }
            Decision::Release { vmid, .. } | Decision::Fail { vmid, .. } => {
                Some(BackendOp::Stop(*vmid))
            }
            Decision::Unmatchable { .. } | Decision::Forget { .. } | Decision::Rebind { .. } => {
                None
            }
        }
    }
}

/// What [`apply`] records.
#[derive(Clone, Debug)]
pub enum Outcome {
    Decided(Decision),
    ResetDone {
        vmid: u32,
        result: Result<(), BackendError>,
    },
    Stopped {
        vmid: u32,
        result: Result<(), BackendError>,
    },
}

fn timeout_ms(cfg: &PoolConfig) -> i64 {
    cfg.agent_timeout.as_millis().min(i64::MAX as u128) as i64
}

fn lab_slots(run: &ActiveRun) -> Vec<LaboratoryAgentSlot> {
    run.scenario
        .lab
        .as_ref()
        .map(|l| l.agents.clone())
        .unwrap_or_default()
}

/// The scene whose tasks are dispatched now.
fn active_scene(run: &ActiveRun) -> Option<u32> {
    if let Some(&(scene, _, _)) = run.pending_queue.first() {
        return Some(scene);
    }
    run.scenario
        .tasks
        .iter()
        .filter(|t| !has_task_result(run, t.id))
        .map(|t| t.scene_id)
        .min()
}

/// Every task of the binding has a result.
fn binding_done(run: &ActiveRun, binding_key: &str) -> bool {
    run.scenario
        .tasks
        .iter()
        .filter(|t| t.binding_key == binding_key)
        .all(|t| has_task_result(run, t.id))
}

/// How long a `Bound` lease's agent may be gone before the lease can move to another
/// agent id of the same VM: longer than an agent restart or a reboot, shorter than the
/// silence that fails the scene (`agent_timeout`).
fn rebind_grace_ms(cfg: &PoolConfig) -> i64 {
    timeout_ms(cfg) / 2
}

/// How long the lease's agent has been disconnected (ms), `None` while connected.
fn bound_agent_gone_for(db: &Database, lease: &VmLease, now: i64) -> Option<i64> {
    let agent = lease.agent_id.as_deref().unwrap_or_default();
    if db.agents.contains_key(agent) {
        return None;
    }
    let seen = db
        .agent_last_seen
        .get(agent)
        .copied()
        .unwrap_or(0)
        .max(lease.since);
    Some(now - seen)
}

/// The open task of the binding that stands for all of them when matching a VM.
fn open_task<'a>(run: &'a ActiveRun, binding_key: &str) -> Option<&'a AgentTask> {
    run.scenario
        .tasks
        .iter()
        .find(|t| t.binding_key == binding_key && !has_task_result(run, t.id))
}

/// Requirements a pool VM's agent must meet for `task`. A VM is identified by its
/// hostname, so the agent id a `Broadcast` copy was pinned to is not one of them.
fn fits(agent: &ConnectAgent, task: &AgentTask, slots: &[LaboratoryAgentSlot]) -> bool {
    let mut unpinned = task.clone();
    unpinned.required_agent_id = None;
    matches_task_requirements(agent, &unpinned, slots)
}

/// Whether `task` may run on `vm`: any task that is not pinned to an agent, and a
/// pinned one when that agent id ever registered with the VM's hostname (an agent
/// that re-enrolled under a new id is still the same VM).
fn pinned_to(db: &Database, task: &AgentTask, vm: &PoolVm) -> bool {
    let Some(id) = &task.required_agent_id else {
        return true;
    };
    db.agents
        .get(id)
        .or_else(|| db.registered_agents.get(id))
        .is_some_and(|a| a.hostname.eq_ignore_ascii_case(&vm.hostname))
}

/// The agent a pool VM registered with, if it ever did: the connected one first,
/// then the most recently seen registration with that hostname.
pub fn pool_agent<'a>(db: &'a Database, vm: &PoolVm) -> Option<&'a ConnectAgent> {
    if let Some(a) = db
        .agents
        .values()
        .find(|a| a.hostname.eq_ignore_ascii_case(&vm.hostname))
    {
        return Some(a);
    }
    db.registered_agents
        .values()
        .filter(|a| a.hostname.eq_ignore_ascii_case(&vm.hostname))
        .max_by_key(|a| db.agent_last_seen.get(&a.id).copied().unwrap_or(0))
}

/// The registered agents of the pool VMs, keyed by agent id.
pub fn pool_agents(db: &Database, cfg: &PoolConfig) -> BTreeMap<String, ConnectAgent> {
    cfg.vms
        .iter()
        .filter_map(|vm| pool_agent(db, vm))
        .map(|a| (a.id.clone(), a.clone()))
        .collect()
}

/// The lease holding `binding_key` of `run_id`, if any.
pub fn lease_for<'a>(db: &'a Database, run_id: &str, binding_key: &str) -> Option<&'a VmLease> {
    db.vm_leases
        .values()
        .find(|l| l.is_live() && l.run_id == run_id && l.binding_key == binding_key)
}

/// The agent the binding's tasks may go to: only a `Bound` lease has one.
pub fn bound_agent<'a>(db: &'a Database, run_id: &str, binding_key: &str) -> Option<&'a str> {
    lease_for(db, run_id, binding_key)
        .filter(|l| l.state == LeaseState::Bound)
        .and_then(|l| l.agent_id.as_deref())
}

fn requirement_text(task: &AgentTask) -> String {
    let mut parts = Vec::new();
    if let Some(os) = &task.required_os {
        parts.push(format!("os={os:?}"));
    }
    if !task.target_environments.is_empty() {
        parts.push("the scene's targets".to_string());
    }
    if parts.is_empty() {
        "the scene's requirements".to_string()
    } else {
        parts.join(", ")
    }
}

/// What to do now. Leases with a hypervisor call in flight are left alone.
pub fn plan(db: &Database, cfg: &PoolConfig, now: i64, in_flight: &BTreeSet<u32>) -> Vec<Decision> {
    let timeout_s = cfg.agent_timeout.as_secs();
    let mut out = Vec::new();
    for (&vmid, lease) in &db.vm_leases {
        if in_flight.contains(&vmid) {
            continue;
        }
        let Some(vm) = cfg.vm(vmid) else {
            out.push(Decision::Forget { vmid });
            continue;
        };
        if lease.state == LeaseState::Releasing {
            if now >= lease.deadline {
                out.push(Decision::Release {
                    vmid,
                    reason: lease.reason.clone(),
                });
            }
            continue;
        }
        let run = db
            .runs
            .get(&lease.run_id)
            .filter(|r| r.run_state == RunState::Running);
        let Some(run) = run else {
            out.push(Decision::Release {
                vmid,
                reason: format!("run {} ended", lease.run_id),
            });
            continue;
        };
        if binding_done(run, &lease.binding_key) {
            out.push(Decision::Release {
                vmid,
                reason: format!("{} finished", lease.binding_key),
            });
            continue;
        }
        if let Some(max) = cfg.max_lease {
            let max_ms = max.as_millis().min(i64::MAX as u128) as i64;
            if lease.acquired_at > 0 && now - lease.acquired_at >= max_ms {
                out.push(Decision::Fail {
                    vmid,
                    message: format!(
                        "VM {vmid} ({}) was held by {} for more than {} s (MOXIDIZE_PROXMOX_MAX_LEASE); its remaining tasks are failed and the VM is released",
                        vm.hostname,
                        lease.binding_key,
                        max.as_secs()
                    ),
                });
                continue;
            }
        }
        match lease.state {
            // Nothing in flight for a lease still resetting: the call was lost with a
            // server restart. Rolling back again is safe.
            LeaseState::Resetting => out.push(Decision::Reset { vmid }),
            LeaseState::WaitingAgent if now >= lease.deadline => out.push(Decision::Fail {
                vmid,
                message: format!(
                    "VM {vmid}: its agent '{}' did not reconnect within {timeout_s} s after the rollback to snapshot '{}'",
                    vm.hostname, cfg.snapshot
                ),
            }),
            LeaseState::Bound => {
                let agent = lease.agent_id.as_deref().unwrap_or_default();
                let gone_for = bound_agent_gone_for(db, lease, now);
                // The VM re-enrolled under a new id (its old connection lingering): the
                // lease follows it, but only after the grace period and never to a
                // rival, an agent that claimed the hostname while the lease's agent
                // was connected.
                let successor = gone_for
                    .filter(|&gone| gone >= rebind_grace_ms(cfg))
                    .and_then(|_| {
                        db.agents.values().find(|a| {
                            a.id != agent
                                && a.hostname.eq_ignore_ascii_case(&vm.hostname)
                                && !lease.rivals.contains(&a.id)
                                && open_task(run, &lease.binding_key)
                                    .is_none_or(|t| fits(a, t, &lab_slots(run)))
                        })
                    });
                if let Some(successor) = successor {
                    out.push(Decision::Rebind {
                        vmid,
                        agent_id: successor.id.clone(),
                    });
                } else if gone_for.is_some_and(|gone| gone >= timeout_ms(cfg)) {
                    out.push(Decision::Fail {
                        vmid,
                        message: format!(
                            "VM {vmid}: its agent '{}' has not been heard from for {timeout_s} s",
                            vm.hostname
                        ),
                    });
                }
            }
            _ => {}
        }
    }

    // Acquisitions: highest priority first, then oldest. A scene gets all the VMs it
    // needs at once or none: a run never holds some while it waits for others, so two
    // runs cannot each hold what the other waits for. The VMs a waiting run could use
    // are kept from the runs behind it, so it is not starved either.
    let mut taken: BTreeSet<u32> = db.vm_leases.keys().copied().collect();
    let mut runs: Vec<(&String, &ActiveRun)> = db
        .runs
        .iter()
        .filter(|(_, r)| r.run_state == RunState::Running && r.pending_build_names.is_empty())
        .collect();
    // A run that already holds part of its scene (a VM given back because its agent
    // did not fit, a lease taken before a restart) is completed first: making it wait
    // behind a claim would recreate the cycle.
    let holds_some = |run_id: &str| {
        db.vm_leases
            .values()
            .any(|l| l.is_live() && l.run_id == run_id)
    };
    runs.sort_by(|a, b| {
        holds_some(b.0)
            .cmp(&holds_some(a.0))
            .then(b.1.priority.cmp(&a.1.priority))
            .then(a.1.created_at.cmp(&b.1.created_at))
    });
    // Pool VMs leased right now by anyone, and what this call adds: the server-wide cap counts both.
    let mut leased_now = db.vm_leases.values().filter(|l| l.is_live()).count();
    for (run_id, run) in runs {
        let Some(scene) = active_scene(run) else {
            continue;
        };
        let slots = lab_slots(run);
        let unmatchable = |binding_key: &str, task: &AgentTask, scene: u32| {
            let scene_name = run
                .scenario
                .scenes
                .get(&scene)
                .cloned()
                .unwrap_or_else(|| format!("#{scene}"));
            Decision::Unmatchable {
                run_id: run_id.clone(),
                binding_key: binding_key.to_string(),
                message: format!(
                    "No VM of the pool can run scene '{scene_name}' (needs {}): no agent in MOXIDIZE_PROXMOX_VMS matches",
                    requirement_text(task)
                ),
            }
        };

        // Lock-step scene: all its VMs at once or none.
        let mut bindings: BTreeMap<&str, &AgentTask> = BTreeMap::new();
        for t in &run.scenario.tasks {
            if t.scene_id == scene
                && !t.lane
                && t.requires_fresh_machine
                && t.required_role.is_executor()
                && !is_server_action(&t.action)
                && !t.binding_key.is_empty()
                && !has_task_result(run, t.id)
            {
                bindings.entry(t.binding_key.as_str()).or_insert(t);
            }
        }
        let mut tentative: BTreeSet<u32> = BTreeSet::new();
        let mut acquire: Vec<Decision> = Vec::new();
        let mut complete = true;
        for (binding_key, task) in bindings {
            if lease_for(db, run_id, binding_key).is_some() {
                continue;
            }
            let pick = pick_vm(db, cfg, task, &slots, &taken, &tentative);
            if let Some(vmid) = pick.vmid {
                tentative.insert(vmid);
                acquire.push(Decision::Acquire {
                    vmid,
                    run_id: run_id.clone(),
                    binding_key: binding_key.to_string(),
                    scene_id: scene,
                });
            } else if pick.possible {
                complete = false;
            } else {
                out.push(unmatchable(binding_key, task, scene));
            }
        }
        // Claimed either way: acquired now, or kept for this run until it can have all.
        taken.extend(tentative);
        if complete {
            leased_now += acquire.len();
            out.extend(acquire);
        }

        // Per-machine scenes: each machine's lane is leased on its own, when it is that
        // machine's turn and the caps allow. A lane that has to wait holds nothing, and it is
        // pinned to its own VM, so no lane waits for a VM another lane of the run holds.
        let cursors = Cursors::of(run);
        let mut lanes: BTreeMap<&str, &AgentTask> = BTreeMap::new();
        for t in &run.scenario.tasks {
            if t.lane
                && t.requires_fresh_machine
                && t.required_role.is_executor()
                && !is_server_action(&t.action)
                && !t.binding_key.is_empty()
                && !has_task_result(run, t.id)
                && cursors.is_open(t)
            {
                lanes.entry(t.binding_key.as_str()).or_insert(t);
            }
        }
        let mut live_in_scene: BTreeMap<u32, usize> = BTreeMap::new();
        for l in db
            .vm_leases
            .values()
            .filter(|l| l.is_live() && l.run_id == *run_id)
        {
            *live_in_scene.entry(l.scene_id).or_default() += 1;
        }
        for (binding_key, task) in lanes {
            if lease_for(db, run_id, binding_key).is_some() {
                continue;
            }
            let none = BTreeSet::new();
            let pick = pick_vm(db, cfg, task, &slots, &taken, &none);
            let Some(vmid) = pick.vmid else {
                if !pick.possible {
                    out.push(unmatchable(binding_key, task, task.scene_id));
                }
                continue;
            };
            let in_scene = live_in_scene.entry(task.scene_id).or_default();
            if task
                .max_parallel
                .is_some_and(|cap| *in_scene >= cap as usize)
                || cfg.max_vms.is_some_and(|cap| leased_now >= cap)
            {
                continue;
            }
            *in_scene += 1;
            leased_now += 1;
            taken.insert(vmid);
            out.push(Decision::Acquire {
                vmid,
                run_id: run_id.clone(),
                binding_key: binding_key.to_string(),
                scene_id: task.scene_id,
            });
        }
    }
    out
}

/// The VM a binding's task could take.
struct VmPick {
    /// A free VM whose agent fits (or has not registered yet, so it is checked when it does).
    vmid: Option<u32>,
    /// Some VM could run it once it is free: waiting makes sense. `false`: nothing ever can.
    possible: bool,
}

/// A free VM for `task`: one whose registered agent fits, else one that never registered. A
/// `Broadcast` copy is pinned to the agent of one VM. `taken` and `tentative` are not free.
fn pick_vm(
    db: &Database,
    cfg: &PoolConfig,
    task: &AgentTask,
    slots: &[LaboratoryAgentSlot],
    taken: &BTreeSet<u32>,
    tentative: &BTreeSet<u32>,
) -> VmPick {
    let mut known: Option<u32> = None;
    let mut unknown: Option<u32> = None;
    let mut possible = false;
    for vm in &cfg.vms {
        let free = !taken.contains(&vm.vmid) && !tentative.contains(&vm.vmid);
        if !pinned_to(db, task, vm) {
            continue;
        }
        match pool_agent(db, vm) {
            Some(agent) => {
                if fits(agent, task, slots) {
                    possible = true;
                    if free && known.is_none() {
                        known = Some(vm.vmid);
                    }
                }
            }
            // Never registered: it may fit, and is checked when its agent registers.
            None => {
                possible = true;
                if free && unknown.is_none() {
                    unknown = Some(vm.vmid);
                }
            }
        }
    }
    VmPick {
        vmid: known.or(unknown),
        possible,
    }
}

/// Records a decision or the outcome of a hypervisor call.
pub fn apply(db: &mut Database, cfg: &PoolConfig, outcome: Outcome, now: i64) {
    match outcome {
        Outcome::Decided(Decision::Acquire {
            vmid,
            run_id,
            binding_key,
            scene_id,
        }) => {
            let known = cfg
                .vm(vmid)
                .and_then(|vm| pool_agent(db, vm))
                .map(|a| a.id.clone());
            log::info!(
                "VM pool: leasing VM {vmid} for {binding_key} of run {run_id}; rolling back to '{}'",
                cfg.snapshot
            );
            if let (Some(agent), Some(run)) = (&known, db.runs.get_mut(&run_id)) {
                // Pre-bind: the binding is this VM's, nobody else may claim it.
                run.scene_agents.insert(binding_key.clone(), agent.clone());
            }
            db.vm_leases.insert(
                vmid,
                VmLease {
                    run_id,
                    binding_key,
                    scene_id,
                    agent_id: known,
                    state: LeaseState::Resetting,
                    deadline: now + timeout_ms(cfg),
                    since: now,
                    reason: String::new(),
                    stop_attempts: 0,
                    acquired_at: now,
                    rivals: BTreeSet::new(),
                },
            );
        }
        Outcome::Decided(Decision::Reset { vmid }) => {
            if let Some(lease) = db.vm_leases.get_mut(&vmid) {
                log::info!("VM pool: rolling VM {vmid} back again after a restart");
                lease.deadline = now + timeout_ms(cfg);
                lease.since = now;
            }
        }
        Outcome::Decided(Decision::Release { vmid, reason }) => {
            if let Some(lease) = db.vm_leases.get_mut(&vmid) {
                if lease.state != LeaseState::Releasing {
                    log::info!("VM pool: releasing VM {vmid} ({reason})");
                    lease.state = LeaseState::Releasing;
                    lease.since = now;
                    lease.reason = reason;
                }
            }
        }
        Outcome::Decided(Decision::Fail { vmid, message }) => {
            log::warn!("VM pool: {message}");
            if let Some(lease) = db.vm_leases.get(&vmid).cloned() {
                fail_binding_tasks(db, &lease.run_id, &lease.binding_key, &message);
            }
            if let Some(lease) = db.vm_leases.get_mut(&vmid) {
                lease.state = LeaseState::Releasing;
                lease.since = now;
                lease.deadline = 0;
                lease.reason = message;
            }
        }
        Outcome::Decided(Decision::Unmatchable {
            run_id,
            binding_key,
            message,
        }) => {
            log::warn!("VM pool: run {run_id}: {message}");
            fail_binding_tasks(db, &run_id, &binding_key, &message);
        }
        Outcome::Decided(Decision::Rebind { vmid, agent_id }) => {
            log::info!("VM pool: VM {vmid}: its bound agent left, moving the lease to {agent_id}");
            if let Some(agent) = db.agents.get(&agent_id).cloned() {
                on_agent_registered(db, cfg, &agent, now);
            }
        }
        Outcome::Decided(Decision::Forget { vmid }) => {
            log::warn!(
                "VM pool: VM {vmid} is no longer in MOXIDIZE_PROXMOX_VMS; dropping its lease without touching it"
            );
            db.vm_leases.remove(&vmid);
        }
        Outcome::ResetDone { vmid, result } => {
            let Some(lease) = db.vm_leases.get(&vmid).cloned() else {
                return;
            };
            if lease.state != LeaseState::Resetting {
                return;
            }
            match result {
                Ok(()) => {
                    if let Some(l) = db.vm_leases.get_mut(&vmid) {
                        l.state = LeaseState::WaitingAgent;
                        l.deadline = now + timeout_ms(cfg);
                        l.since = now;
                    }
                }
                Err(e) => {
                    let host = cfg.vm(vmid).map(|v| v.hostname.as_str()).unwrap_or("?");
                    apply(
                        db,
                        cfg,
                        Outcome::Decided(Decision::Fail {
                            vmid,
                            message: format!(
                                "VM {vmid} ({host}): rollback to snapshot '{}' and start failed: {e}",
                                cfg.snapshot
                            ),
                        }),
                        now,
                    );
                }
            }
        }
        Outcome::Stopped { vmid, result } => match result {
            Ok(()) => {
                if db
                    .vm_leases
                    .get(&vmid)
                    .is_some_and(|l| l.state == LeaseState::Releasing)
                {
                    db.vm_leases.remove(&vmid);
                }
            }
            Err(e) => {
                if let Some(lease) = db.vm_leases.get_mut(&vmid) {
                    lease.stop_attempts += 1;
                    let backoff =
                        (15_000i64 << lease.stop_attempts.min(5)).min(MAX_STOP_BACKOFF_MS);
                    lease.deadline = now + backoff;
                    log::warn!(
                        "VM pool: stopping VM {vmid} failed (attempt {}): {e}; trying again in {} s",
                        lease.stop_attempts,
                        backoff / 1_000
                    );
                }
            }
        },
    }
}

/// Called when an agent registers. A pool VM's agent that reconnects after its
/// rollback binds its lease; one that does not fit the scene gives the lease back so
/// another VM is tried. A bound agent that comes back under a new id keeps its
/// lease, but only once the old id is disconnected: a lease and its reservations
/// never move away from a connected agent. The hostname is compared case-insensitively.
pub fn on_agent_registered(db: &mut Database, cfg: &PoolConfig, agent: &ConnectAgent, now: i64) {
    let Some(vm) = cfg.vm_for_hostname(&agent.hostname) else {
        return;
    };
    let vmid = vm.vmid;
    let Some(lease) = db.vm_leases.get(&vmid).cloned() else {
        return;
    };
    // Another connected agent registered with the same hostname: two machines claim
    // one pool VM. The lease never moves away from a connected agent.
    let rivals: Vec<String> = db
        .agents
        .values()
        .filter(|a| a.id != agent.id && a.hostname.eq_ignore_ascii_case(&vm.hostname))
        .map(|a| a.id.clone())
        .collect();
    if !rivals.is_empty() {
        log::warn!(
            "VM pool: agents {:?} and {} are connected with the hostname '{}' of VM {vmid}; check that only the VM uses that hostname",
            rivals,
            agent.id,
            vm.hostname
        );
    }
    let fits_scene = db.runs.get(&lease.run_id).is_some_and(|run| {
        let slots = lab_slots(run);
        open_task(run, &lease.binding_key).is_none_or(|t| fits(agent, t, &slots))
    });
    if lease.state == LeaseState::Bound {
        let current = lease.agent_id.as_deref().unwrap_or_default();
        if current == agent.id {
            return;
        }
        let gone_for = bound_agent_gone_for(db, &lease, now);
        let refuse = if gone_for.is_none() {
            if let Some(l) = db.vm_leases.get_mut(&vmid) {
                l.rivals.insert(agent.id.clone());
            }
            Some("its agent is connected; this one is a rival and never gets the lease")
        } else if lease.rivals.contains(&agent.id) {
            Some("this agent claimed the hostname while the lease's agent was connected")
        } else if gone_for.is_some_and(|gone| gone < rebind_grace_ms(cfg)) {
            Some("its agent has only just disconnected (a restart?); the lease waits for it")
        } else if !fits_scene {
            Some("this agent does not fit the scene")
        } else {
            None
        };
        if let Some(why) = refuse {
            log::warn!(
                "VM pool: agent {} registered with the hostname of VM {vmid}, bound to {current} for {} of run {}: not moving the lease ({why})",
                agent.id,
                lease.binding_key,
                lease.run_id
            );
            return;
        }
    } else if lease.state != LeaseState::WaitingAgent {
        return;
    }
    if !fits_scene {
        log::warn!(
            "VM pool: the agent of VM {vmid} ('{}') does not fit {} of run {}; trying another VM",
            agent.hostname,
            lease.binding_key,
            lease.run_id
        );
        if let Some(l) = db.vm_leases.get_mut(&vmid) {
            l.state = LeaseState::Releasing;
            l.since = now;
            l.deadline = 0;
            l.reason = "its agent does not fit the scene".to_string();
        }
        return;
    }
    log::info!(
        "VM pool: VM {vmid} is back as agent {} ('{}'); {} of run {} goes to it",
        agent.id,
        agent.hostname,
        lease.binding_key,
        lease.run_id
    );
    if let Some(l) = db.vm_leases.get_mut(&vmid) {
        l.state = LeaseState::Bound;
        l.agent_id = Some(agent.id.clone());
        l.deadline = 0;
        l.since = now;
    }
    if let Some(run) = db.runs.get_mut(&lease.run_id) {
        run.scene_agents
            .insert(lease.binding_key.clone(), agent.id.clone());
        for t in run.scenario.tasks.iter_mut() {
            if t.binding_key == lease.binding_key && t.required_agent_id.is_some() {
                t.required_agent_id = Some(agent.id.clone());
            }
        }
        for owner in run.reserved_tasks.values_mut() {
            if lease.agent_id.as_deref() == Some(owner.as_str()) {
                *owner = agent.id.clone();
            }
        }
    }
    db.agent_runs
        .entry(agent.id.clone())
        .or_default()
        .insert(lease.run_id.clone());
}

/// After a server restart: an agent may need a while to reconnect, so a lease still
/// waiting for one gets a new deadline. `Resetting` and `Releasing` leases are picked
/// up by [`plan`] (nothing is in flight any more).
pub fn recover(db: &mut Database, cfg: &PoolConfig, now: i64) {
    for (vmid, lease) in db.vm_leases.iter_mut() {
        log::info!(
            "VM pool: resuming lease of VM {vmid} ({:?}, {} of run {})",
            lease.state,
            lease.binding_key,
            lease.run_id
        );
        if lease.acquired_at == 0 {
            // Saved before leases recorded it: count from now, so it can still expire.
            lease.acquired_at = now;
        }
        match lease.state {
            LeaseState::WaitingAgent => lease.deadline = now + timeout_ms(cfg),
            LeaseState::Bound => lease.since = lease.since.max(now),
            LeaseState::Releasing => lease.deadline = 0,
            LeaseState::Resetting => {}
        }
    }
}

/// Takes a VM out of `in_flight` when its call ends, however it ends.
struct InFlightGuard {
    set: Arc<Mutex<BTreeSet<u32>>>,
    vmid: u32,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.vmid);
    }
}

/// Runs [`plan`] and [`apply`] every few seconds and the hypervisor calls they ask for,
/// each in its own task. Lock order: the database, then `in_flight`.
pub struct PoolDriver {
    cfg: Arc<PoolConfig>,
    backend: Arc<dyn VmBackend>,
    db: Arc<Mutex<Database>>,
    in_flight: Arc<Mutex<BTreeSet<u32>>>,
}

impl PoolDriver {
    pub fn new(
        cfg: Arc<PoolConfig>,
        backend: Arc<dyn VmBackend>,
        db: Arc<Mutex<Database>>,
    ) -> Self {
        Self {
            cfg,
            backend,
            db,
            in_flight: Arc::default(),
        }
    }

    /// Picks up the leases a previous server process left.
    pub fn recover(&self) {
        let mut db = self.db.lock().unwrap_or_else(|p| p.into_inner());
        if !db.vm_leases.is_empty() {
            recover(&mut db, &self.cfg, crate::utils::now_milliseconds());
            db.save();
        }
    }

    /// One round: decide under the lock, then start the hypervisor calls without it.
    /// Returns the calls' tasks (tests wait for them; the loop does not).
    pub fn tick(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let now = crate::utils::now_milliseconds();
        let ops: Vec<BackendOp> = {
            let mut db = self.db.lock().unwrap_or_else(|p| p.into_inner());
            let mut in_flight = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
            let decisions = plan(&db, &self.cfg, now, &in_flight);
            if decisions.is_empty() {
                return Vec::new();
            }
            let mut ops = Vec::new();
            for decision in decisions {
                if let Some(op) = decision.backend_op() {
                    in_flight.insert(op.vmid());
                    ops.push(op);
                }
                apply(&mut db, &self.cfg, Outcome::Decided(decision), now);
            }
            db.save();
            ops
        };
        ops.into_iter()
            .map(|op| {
                let backend = self.backend.clone();
                let cfg = self.cfg.clone();
                let db = self.db.clone();
                let in_flight = self.in_flight.clone();
                tokio::spawn(async move {
                    // Frees the VM for `plan` even if the call panics.
                    let _guard = InFlightGuard {
                        set: in_flight.clone(),
                        vmid: op.vmid(),
                    };
                    let outcome = match op {
                        BackendOp::Reset(vmid) => Outcome::ResetDone {
                            vmid,
                            result: backend.reset_and_start(vmid, &cfg.snapshot).await,
                        },
                        BackendOp::Stop(vmid) => Outcome::Stopped {
                            vmid,
                            result: backend.stop(vmid).await,
                        },
                    };
                    let mut db = db.lock().unwrap_or_else(|p| p.into_inner());
                    apply(&mut db, &cfg, outcome, crate::utils::now_milliseconds());
                    in_flight
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&op.vmid());
                    db.save();
                })
            })
            .collect()
    }

    /// Runs the driver for the life of the process.
    pub fn spawn(self) {
        tokio::spawn(async move {
            self.recover();
            let mut ticker = tokio::time::interval(TICK);
            loop {
                ticker.tick().await;
                drop(self.tick());
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests;
