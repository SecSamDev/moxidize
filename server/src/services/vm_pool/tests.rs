//! The lease state machine (`plan`/`apply`/`on_agent_registered`/`recover`) and the
//! driver, against a fake hypervisor. Nothing here talks to a real one.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use moxidize_core::{
    action::TestActionType,
    api::agent::{AgentRole, Arch, ConnectAgent, Os},
    parameters::TestParameters,
    tasks::AgentTask,
};

use super::*;
use crate::{
    config::Secret,
    domains::scenario::CalculatedScenario,
    repository::memory::{ActiveRun, Database, RunState},
};

const RUN: &str = "run-1";
const T0: i64 = 1_000_000;
const TIMEOUT_MS: i64 = 600_000;

pub(crate) fn cfg() -> PoolConfig {
    PoolConfig {
        url: "https://hv.lab.example:8006".into(),
        token_id: Secret::new("automation@pve!moxidize"),
        token_secret: Secret::new("not-a-real-secret"),
        node: "node-1".into(),
        tls: crate::config::PoolTls::Insecure,
        vms: vec![
            PoolVm {
                vmid: 3001,
                hostname: "WIN-A".into(),
            },
            PoolVm {
                vmid: 3002,
                hostname: "win-b".into(),
            },
            PoolVm {
                vmid: 3003,
                hostname: "lnx-c".into(),
            },
        ],
        snapshot: "Init".into(),
        agent_timeout: Duration::from_millis(TIMEOUT_MS as u64),
        max_lease: None,
        max_vms: None,
    }
}

pub(crate) fn agent(id: &str, hostname: &str, os: Os) -> ConnectAgent {
    ConnectAgent {
        id: id.into(),
        hostname: hostname.into(),
        os,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: Default::default(),
    }
}

fn task(id: u32, scene: u32, phase: u32, binding: &str, fresh: bool) -> AgentTask {
    AgentTask {
        id,
        run_id: RUN.into(),
        scene_id: scene,
        phase_index: phase,
        limit: 1000,
        required_role: AgentRole::RunExecutor,
        required_os: Some(Os::Windows),
        binding_key: binding.into(),
        requires_fresh_machine: fresh,
        action: TestActionType::Install,
        parameters: TestParameters::new(),
        ..Default::default()
    }
}

fn run_with(id: &str, tasks: Vec<AgentTask>) -> ActiveRun {
    ActiveRun {
        run_id: id.into(),
        pending_queue: tasks
            .iter()
            .map(|t| (t.scene_id, t.phase_index, t.id))
            .collect(),
        scenario: CalculatedScenario {
            name: "s".into(),
            tasks,
            ..Default::default()
        },
        created_at: T0,
        ..Default::default()
    }
}

/// A run with a two-phase fresh scene (`scene:0`) and the three pool VMs' agents
/// registered but offline (the VMs are stopped).
fn db_two_phase() -> Database {
    let mut db = Database::default();
    db.runs.insert(
        RUN.into(),
        run_with(
            RUN,
            vec![
                task(0, 0, 0, "scene:0", true),
                task(1, 0, 1, "scene:0", true),
            ],
        ),
    );
    for (id, host, os) in [
        ("id-a", "win-a", Os::Windows),
        ("id-b", "WIN-B", Os::Windows),
        ("id-c", "lnx-c", Os::Linux),
    ] {
        db.registered_agents.insert(id.into(), agent(id, host, os));
    }
    db
}

fn result(db: &mut Database, run: &str, id: u32, agent: &str) {
    let t = db.runs[run]
        .scenario
        .tasks
        .iter()
        .find(|t| t.id == id)
        .unwrap()
        .clone();
    let mut r: moxidize_core::tasks::AgentTaskResult = t.into();
    r.run_id = run.into();
    r.agent = agent.into();
    crate::services::production::ProductionService::record_result(db, r);
}

fn none() -> BTreeSet<u32> {
    BTreeSet::new()
}

fn decide(db: &mut Database, cfg: &PoolConfig, now: i64) -> Vec<Decision> {
    let decisions = plan(db, cfg, now, &none());
    for d in &decisions {
        apply(db, cfg, Outcome::Decided(d.clone()), now);
    }
    decisions
}

fn error_of(db: &Database, run: &str, id: u32) -> Option<String> {
    db.runs[run]
        .state
        .values()
        .find_map(|s| s.results.get(&id))
        .and_then(|r| r.result.as_ref().err().map(|e| e.to_string()))
}

#[test]
fn a_lease_goes_resetting_waiting_bound_releasing_and_ends() {
    let cfg = cfg();
    let mut db = db_two_phase();

    let d = decide(&mut db, &cfg, T0);
    assert_eq!(
        d,
        vec![Decision::Acquire {
            vmid: 3001,
            run_id: RUN.into(),
            binding_key: "scene:0".into(),
            scene_id: 0
        }]
    );
    assert_eq!(d[0].backend_op(), Some(BackendOp::Reset(3001)));
    let lease = &db.vm_leases[&3001];
    assert_eq!(lease.state, LeaseState::Resetting);
    assert_eq!(lease.deadline, T0 + TIMEOUT_MS);
    // Pre-bound to the VM's known agent: no other agent can claim the scene.
    assert_eq!(db.runs[RUN].scene_agents["scene:0"], "id-a");

    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0 + 10,
    );
    assert_eq!(db.vm_leases[&3001].state, LeaseState::WaitingAgent);
    assert_eq!(db.vm_leases[&3001].deadline, T0 + 10 + TIMEOUT_MS);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), None);

    let a = agent("id-a", "win-a", Os::Windows);
    db.agents.insert(a.id.clone(), a.clone());
    on_agent_registered(&mut db, &cfg, &a, T0 + 20);
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Bound);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    assert!(db.agent_runs["id-a"].contains(RUN));

    // Both phases on that one VM: nothing new is decided in between.
    result(&mut db, RUN, 0, "id-a");
    assert!(plan(&db, &cfg, T0 + 30, &none()).is_empty());
    result(&mut db, RUN, 1, "id-a");

    let d = decide(&mut db, &cfg, T0 + 40);
    assert!(
        matches!(&d[..], [Decision::Release { vmid: 3001, .. }]),
        "{d:?}"
    );
    assert_eq!(d[0].backend_op(), Some(BackendOp::Stop(3001)));
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Releasing);
    assert!(lease_for(&db, RUN, "scene:0").is_none());

    apply(
        &mut db,
        &cfg,
        Outcome::Stopped {
            vmid: 3001,
            result: Ok(()),
        },
        T0 + 50,
    );
    assert!(db.vm_leases.is_empty());
}

#[test]
fn a_two_phase_fresh_scene_leases_one_vm_not_one_per_phase() {
    let cfg = cfg();
    let mut db = db_two_phase();
    let first = decide(&mut db, &cfg, T0);
    assert_eq!(first.len(), 1, "{first:?}");
    // Later rounds, while the VM resets and boots, never ask for a second one.
    assert!(plan(&db, &cfg, T0 + 5, &BTreeSet::from([3001])).is_empty());
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0 + 6,
    );
    assert!(plan(&db, &cfg, T0 + 7, &none()).is_empty());
    assert_eq!(db.vm_leases.len(), 1);
}

#[test]
fn a_vm_whose_agent_fits_is_preferred_and_an_unknown_one_is_the_fallback() {
    let cfg = cfg();
    let mut db = db_two_phase();
    // A Linux scene: only lnx-c fits.
    for t in db.runs.get_mut(RUN).unwrap().scenario.tasks.iter_mut() {
        t.required_os = Some(Os::Linux);
    }
    let d = plan(&db, &cfg, T0, &none());
    assert!(
        matches!(&d[..], [Decision::Acquire { vmid: 3003, .. }]),
        "{d:?}"
    );

    // lnx-c is busy and win-b never registered: win-b is tried, its agent is checked
    // when it registers.
    db.vm_leases.insert(
        3003,
        VmLease {
            run_id: "other".into(),
            binding_key: "scene:9".into(),
            state: LeaseState::Bound,
            ..Default::default()
        },
    );
    db.registered_agents.remove("id-b");
    let d = plan(&db, &cfg, T0, &none());
    assert!(
        d.iter()
            .any(|d| matches!(d, Decision::Acquire { vmid: 3002, .. })),
        "{d:?}"
    );
}

#[test]
fn a_registered_agent_that_does_not_fit_hands_the_lease_back() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.registered_agents.remove("id-b");
    db.registered_agents.remove("id-a");
    decide(&mut db, &cfg, T0);
    assert!(db.vm_leases.contains_key(&3001));
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    // VM 3001 turns out to run Linux.
    let wrong = agent("id-a", "WIN-A", Os::Linux);
    db.agents.insert(wrong.id.clone(), wrong.clone());
    db.registered_agents.insert(wrong.id.clone(), wrong.clone());
    on_agent_registered(&mut db, &cfg, &wrong, T0 + 1);
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Releasing);
    assert!(
        error_of(&db, RUN, 0).is_none(),
        "no task is failed for that"
    );
    let d = plan(&db, &cfg, T0 + 2, &none());
    assert!(d.contains(&Decision::Acquire {
        vmid: 3002,
        run_id: RUN.into(),
        binding_key: "scene:0".into(),
        scene_id: 0
    }));
}

#[test]
fn no_fitting_vm_at_all_fails_the_scene_with_a_clear_message() {
    let cfg = cfg();
    let mut db = db_two_phase();
    for t in db.runs.get_mut(RUN).unwrap().scenario.tasks.iter_mut() {
        t.required_os = Some(Os::Mac);
    }
    let d = decide(&mut db, &cfg, T0);
    assert!(matches!(&d[..], [Decision::Unmatchable { .. }]), "{d:?}");
    let err = error_of(&db, RUN, 0).unwrap();
    assert!(err.contains("No VM of the pool"), "{err}");
    assert!(error_of(&db, RUN, 1).is_some());
    assert_eq!(db.runs[RUN].run_state, RunState::Failed);
    assert!(db.vm_leases.is_empty());
}

#[test]
fn an_agent_that_never_comes_back_fails_the_scene_and_the_vm_is_stopped() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    assert!(plan(&db, &cfg, T0 + TIMEOUT_MS - 1, &none()).is_empty());
    let d = decide(&mut db, &cfg, T0 + TIMEOUT_MS);
    assert!(
        matches!(&d[..], [Decision::Fail { vmid: 3001, .. }]),
        "{d:?}"
    );
    assert_eq!(d[0].backend_op(), Some(BackendOp::Stop(3001)));
    let err = error_of(&db, RUN, 0).unwrap();
    assert!(
        err.contains("WIN-A") && err.contains("did not reconnect") && err.contains("'Init'"),
        "{err}"
    );
    assert!(error_of(&db, RUN, 1).is_some());
    assert_eq!(db.runs[RUN].run_state, RunState::Failed);
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Releasing);
}

#[test]
fn a_hypervisor_error_fails_the_scene() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Err(BackendError(
                "HTTP 500: snapshot 'Init' does not exist".into(),
            )),
        },
        T0,
    );
    let err = error_of(&db, RUN, 0).unwrap();
    assert!(
        err.contains("VM 3001") && err.contains("does not exist"),
        "{err}"
    );
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Releasing);
    let d = plan(&db, &cfg, T0 + 1, &none());
    assert!(
        matches!(&d[..], [Decision::Release { vmid: 3001, .. }]),
        "{d:?}"
    );
}

#[test]
fn the_agent_binds_whatever_the_case_of_its_hostname() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    // A machine that is not in the allowlist changes nothing.
    on_agent_registered(&mut db, &cfg, &agent("x", "win-a-2", Os::Windows), T0);
    assert_eq!(db.vm_leases[&3001].state, LeaseState::WaitingAgent);
    // The allowlist says WIN-A, the agent says win-a, and comes back under a new id.
    let back = agent("id-a-new", "win-a", Os::Windows);
    on_agent_registered(&mut db, &cfg, &back, T0 + 1);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a-new"));
    assert_eq!(db.runs[RUN].scene_agents["scene:0"], "id-a-new");
    // Re-enrolled again while bound, once id-a-new has been gone for the grace
    // period: the lease follows the VM, not the id.
    let again = agent("id-a-3", "Win-A", Os::Windows);
    on_agent_registered(&mut db, &cfg, &again, T0 + 2 + TIMEOUT_MS / 2);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a-3"));
}

#[test]
fn a_registration_while_the_vm_resets_does_not_bind() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    // The old, about-to-be-stopped VM reconnecting before the rollback.
    on_agent_registered(&mut db, &cfg, &agent("id-a", "win-a", Os::Windows), T0);
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Resetting);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), None);
}

#[test]
fn a_stopped_run_releases_its_vm_and_the_next_run_gets_it_rolled_back_again() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    on_agent_registered(&mut db, &cfg, &agent("id-a", "win-a", Os::Windows), T0);

    // `stop_run` drops the run; an abort leaves it Aborted. Either releases.
    let mut aborted = db.clone();
    aborted
        .runs
        .get_mut(RUN)
        .unwrap()
        .transition_state(RunState::Aborted)
        .unwrap();
    let d = plan(&aborted, &cfg, T0 + 1, &none());
    assert!(
        matches!(&d[..], [Decision::Release { vmid: 3001, .. }]),
        "{d:?}"
    );

    let mut next = db.runs.remove(RUN).unwrap();
    let d = decide(&mut db, &cfg, T0 + 1);
    assert!(
        matches!(&d[..], [Decision::Release { vmid: 3001, .. }]),
        "{d:?}"
    );
    apply(
        &mut db,
        &cfg,
        Outcome::Stopped {
            vmid: 3001,
            result: Ok(()),
        },
        T0 + 2,
    );
    assert!(db.vm_leases.is_empty());

    next.run_id = "run-2".into();
    db.runs.insert("run-2".into(), next);
    let d = decide(&mut db, &cfg, T0 + 3);
    assert_eq!(
        d,
        vec![Decision::Acquire {
            vmid: 3001,
            run_id: "run-2".into(),
            binding_key: "scene:0".into(),
            scene_id: 0
        }]
    );
    // An acquisition always means a rollback first.
    assert_eq!(d[0].backend_op(), Some(BackendOp::Reset(3001)));
}

#[test]
fn a_vm_that_will_not_stop_is_retried_with_backoff() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    db.runs.clear();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::Stopped {
            vmid: 3001,
            result: Err(BackendError("HTTP 500: busy".into())),
        },
        T0,
    );
    let lease = &db.vm_leases[&3001];
    assert_eq!(lease.stop_attempts, 1);
    assert!(lease.deadline > T0);
    assert!(plan(&db, &cfg, T0 + 1, &none()).is_empty());
    let d = plan(&db, &cfg, lease.deadline, &none());
    assert!(
        matches!(&d[..], [Decision::Release { vmid: 3001, .. }]),
        "{d:?}"
    );
}

#[test]
fn a_bound_agent_that_goes_silent_fails_the_scene() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    on_agent_registered(&mut db, &cfg, &agent("id-a", "win-a", Os::Windows), T0);
    db.agent_last_seen.insert("id-a".into(), T0 + 100);
    // Still connected: never failed, however long a task takes.
    db.agents
        .insert("id-a".into(), agent("id-a", "win-a", Os::Windows));
    assert!(plan(&db, &cfg, T0 + 10 * TIMEOUT_MS, &none()).is_empty());
    // Gone, but not for long (a reboot in the scene).
    db.agents.remove("id-a");
    assert!(plan(&db, &cfg, T0 + 100 + TIMEOUT_MS - 1, &none()).is_empty());
    let d = decide(&mut db, &cfg, T0 + 100 + TIMEOUT_MS);
    assert!(
        matches!(&d[..], [Decision::Fail { vmid: 3001, .. }]),
        "{d:?}"
    );
    assert!(error_of(&db, RUN, 0)
        .unwrap()
        .contains("has not been heard from"));
}

#[test]
fn leases_with_a_call_in_flight_are_left_alone() {
    let cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    db.runs.clear();
    assert!(plan(&db, &cfg, T0 + 10 * TIMEOUT_MS, &BTreeSet::from([3001])).is_empty());
}

#[test]
fn a_vm_taken_out_of_the_allowlist_is_never_touched_again() {
    let mut cfg = cfg();
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    cfg.vms.retain(|v| v.vmid != 3001);
    let d = plan(&db, &cfg, T0, &none());
    assert!(d.contains(&Decision::Forget { vmid: 3001 }), "{d:?}");
    assert_eq!(Decision::Forget { vmid: 3001 }.backend_op(), None);
    apply(
        &mut db,
        &cfg,
        Outcome::Decided(Decision::Forget { vmid: 3001 }),
        T0,
    );
    assert!(!db.vm_leases.contains_key(&3001));
}

#[test]
fn leases_survive_a_server_restart() {
    let cfg = cfg();
    let mut db = db_two_phase();
    // A second run with its own fresh scene, to have three leases in three states.
    db.runs.insert(
        "run-2".into(),
        run_with("run-2", vec![task(0, 0, 0, "scene:0", true)]),
    );
    db.runs.insert(
        "run-3".into(),
        run_with("run-3", vec![task(0, 0, 0, "scene:0", true)]),
    );
    decide(&mut db, &cfg, T0);
    assert_eq!(db.vm_leases.len(), 2, "{:?}", db.vm_leases);
    // run-1 → 3001 waiting for its agent; run-2 → 3002 still resetting.
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    // lnx-c does not fit run-3's Windows scene; give it a lease being released by hand.
    db.vm_leases.insert(
        3003,
        VmLease {
            run_id: "run-3".into(),
            binding_key: "scene:0".into(),
            state: LeaseState::Releasing,
            reason: "scene finished".into(),
            ..Default::default()
        },
    );

    // The process dies; the snapshot on disk is all that is left.
    let json = serde_json::to_string(&db).unwrap();
    let mut back: Database = serde_json::from_str(&json).unwrap();
    assert_eq!(back.vm_leases, db.vm_leases);

    // Hours later: the waiting lease is not failed at once, its agent gets time.
    let later = T0 + 5 * TIMEOUT_MS;
    recover(&mut back, &cfg, later);
    assert_eq!(back.vm_leases[&3001].deadline, later + TIMEOUT_MS);
    let d = plan(&back, &cfg, later, &none());
    assert!(d.contains(&Decision::Reset { vmid: 3002 }), "{d:?}");
    assert!(
        d.iter()
            .any(|d| matches!(d, Decision::Release { vmid: 3003, .. })),
        "{d:?}"
    );
    assert!(
        !d.iter().any(|d| matches!(d, Decision::Fail { .. })),
        "{d:?}"
    );
    apply(
        &mut back,
        &cfg,
        Outcome::Decided(Decision::Reset { vmid: 3002 }),
        later,
    );
    assert_eq!(back.vm_leases[&3002].deadline, later + TIMEOUT_MS);
    // And the agent reconnecting to the new process binds as usual.
    on_agent_registered(
        &mut back,
        &cfg,
        &agent("id-a", "WIN-A", Os::Windows),
        later + 1,
    );
    assert_eq!(bound_agent(&back, RUN, "scene:0"), Some("id-a"));
}

#[test]
fn a_database_written_before_the_pool_still_loads() {
    let db: Database = serde_json::from_value(serde_json::json!({
        "agents": {},
        "scenarios": {},
    }))
    .unwrap();
    assert!(db.vm_leases.is_empty());
    let lease: VmLease = serde_json::from_value(serde_json::json!({
        "run_id": "r",
        "binding_key": "scene:0",
    }))
    .unwrap();
    assert_eq!(lease.state, LeaseState::Resetting);
}

#[test]
fn runs_that_ignore_fresh_or_wait_for_a_build_lease_nothing() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.get_mut(RUN).unwrap().pending_build_names = vec!["b".into()];
    assert!(plan(&db, &cfg, T0, &none()).is_empty());
    let mut db = db_two_phase();
    // `--ignore-fresh` clears the flag before the tasks are built.
    for t in db.runs.get_mut(RUN).unwrap().scenario.tasks.iter_mut() {
        t.requires_fresh_machine = false;
    }
    assert!(plan(&db, &cfg, T0, &none()).is_empty());
}

#[test]
fn only_the_active_scene_leases_a_vm() {
    let cfg = cfg();
    let mut db = Database::default();
    db.runs.insert(
        RUN.into(),
        run_with(
            RUN,
            vec![
                task(0, 0, 0, "scene:0", false),
                task(1, 1, 0, "scene:1", true),
            ],
        ),
    );
    assert!(plan(&db, &cfg, T0, &none()).is_empty());
    result(&mut db, RUN, 0, "fixed");
    let d = plan(&db, &cfg, T0, &none());
    assert!(
        matches!(&d[..], [Decision::Acquire { binding_key, .. }] if binding_key == "scene:1"),
        "{d:?}"
    );
}

/// Records the calls; checks that the database is not locked while one runs.
struct FakeBackend {
    db: Arc<Mutex<Database>>,
    calls: Mutex<Vec<String>>,
    fail_reset: bool,
}

#[async_trait]
impl VmBackend for FakeBackend {
    async fn reset_and_start(&self, vmid: u32, snapshot: &str) -> Result<(), BackendError> {
        assert!(
            self.db.try_lock().is_ok(),
            "the database is locked during a hypervisor call"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.calls
            .lock()
            .unwrap()
            .push(format!("reset {vmid} {snapshot}"));
        if self.fail_reset {
            Err(BackendError("rollback failed".into()))
        } else {
            Ok(())
        }
    }
    async fn stop(&self, vmid: u32) -> Result<(), BackendError> {
        assert!(self.db.try_lock().is_ok());
        self.calls.lock().unwrap().push(format!("stop {vmid}"));
        Ok(())
    }
}

async fn run_tick(driver: &PoolDriver) {
    for h in driver.tick() {
        h.await.unwrap();
    }
}

#[tokio::test]
async fn the_driver_calls_the_hypervisor_without_holding_the_database() {
    let db = Arc::new(Mutex::new(db_two_phase()));
    let backend = Arc::new(FakeBackend {
        db: db.clone(),
        calls: Mutex::default(),
        fail_reset: false,
    });
    let driver = PoolDriver::new(Arc::new(cfg()), backend.clone(), db.clone());
    run_tick(&driver).await;
    assert_eq!(*backend.calls.lock().unwrap(), vec!["reset 3001 Init"]);
    assert_eq!(
        db.lock().unwrap().vm_leases[&3001].state,
        LeaseState::WaitingAgent
    );
    // Nothing more to do until the agent is back.
    run_tick(&driver).await;
    assert_eq!(backend.calls.lock().unwrap().len(), 1);

    {
        let mut guard = db.lock().unwrap();
        let a = agent("id-a", "win-a", Os::Windows);
        on_agent_registered(&mut guard, &cfg(), &a, crate::utils::now_milliseconds());
        result(&mut guard, RUN, 0, "id-a");
        result(&mut guard, RUN, 1, "id-a");
    }
    run_tick(&driver).await;
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["reset 3001 Init", "stop 3001"]
    );
    assert!(db.lock().unwrap().vm_leases.is_empty());
}

#[tokio::test]
async fn the_driver_fails_the_scene_when_the_rollback_fails() {
    let db = Arc::new(Mutex::new(db_two_phase()));
    let backend = Arc::new(FakeBackend {
        db: db.clone(),
        calls: Mutex::default(),
        fail_reset: true,
    });
    let driver = PoolDriver::new(Arc::new(cfg()), backend.clone(), db.clone());
    run_tick(&driver).await;
    run_tick(&driver).await;
    assert_eq!(
        *backend.calls.lock().unwrap(),
        vec!["reset 3001 Init", "stop 3001"]
    );
    let guard = db.lock().unwrap();
    assert!(error_of(&guard, RUN, 0)
        .unwrap()
        .contains("rollback failed"));
    assert!(guard.vm_leases.is_empty());
}

#[test]
fn a_broadcast_copy_stays_with_its_vm_when_the_agent_re_enrolled() {
    let cfg = cfg();
    let mut db = db_two_phase();
    for t in db.runs.get_mut(RUN).unwrap().scenario.tasks.iter_mut() {
        t.required_agent_id = Some("id-b".into());
        t.binding_key = "scene:0:agent:id-b".into();
    }
    // win-b's agent came back once under a new id, which is the one now connected.
    db.agents
        .insert("id-b2".into(), agent("id-b2", "win-b", Os::Windows));
    let d = plan(&db, &cfg, T0, &none());
    assert_eq!(
        d,
        vec![Decision::Acquire {
            vmid: 3002,
            run_id: RUN.into(),
            binding_key: "scene:0:agent:id-b".into(),
            scene_id: 0
        }]
    );
    for d in &d {
        apply(&mut db, &cfg, Outcome::Decided(d.clone()), T0);
    }
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3002,
            result: Ok(()),
        },
        T0,
    );
    on_agent_registered(&mut db, &cfg, &agent("id-b2", "WIN-B", Os::Windows), T0);
    assert_eq!(bound_agent(&db, RUN, "scene:0:agent:id-b"), Some("id-b2"));
    // The copies now name the agent they will run on.
    assert!(db.runs[RUN]
        .scenario
        .tasks
        .iter()
        .all(|t| t.required_agent_id.as_deref() == Some("id-b2")));
}

/// A Broadcast-like scene of run `id`: one copy per VM agent.
fn broadcast_run(id: &str, created_at: i64) -> ActiveRun {
    let mut run = run_with(
        id,
        vec![
            task(0, 0, 0, "scene:0:agent:id-a", true),
            task(1, 0, 0, "scene:0:agent:id-b", true),
        ],
    );
    run.scenario.tasks[0].required_agent_id = Some("id-a".into());
    run.scenario.tasks[1].required_agent_id = Some("id-b".into());
    run.created_at = created_at;
    run
}

/// A per-machine run: each machine's copies are a lane of their own.
fn lane_run(id: &str, created_at: i64) -> ActiveRun {
    let mut run = broadcast_run(id, created_at);
    for t in &mut run.scenario.tasks {
        t.lane = true;
        t.per_machine = true;
    }
    run
}

fn acquired(d: &[Decision]) -> Vec<(String, u32)> {
    d.iter()
        .filter_map(|d| match d {
            Decision::Acquire { vmid, run_id, .. } => Some((run_id.clone(), *vmid)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_per_machine_scene_leases_each_vm_without_waiting_for_the_others() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.clear();
    db.runs.insert("lanes".into(), lane_run("lanes", T0));
    // 3001 is busy elsewhere: id-b's lane starts anyway (a lock-step scene would wait for both).
    db.vm_leases.insert(
        3001,
        VmLease {
            run_id: "third".into(),
            binding_key: "scene:0".into(),
            state: LeaseState::Bound,
            ..Default::default()
        },
    );
    assert_eq!(
        acquired(&plan(&db, &cfg, T0, &none())),
        vec![("lanes".to_string(), 3002)]
    );
    // And a lock-step run in the same state acquires nothing.
    db.runs.clear();
    db.runs.insert("lock".into(), broadcast_run("lock", T0));
    assert!(acquired(&plan(&db, &cfg, T0, &none())).is_empty());
}

#[test]
fn the_scenes_max_parallel_limits_its_live_vms() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.clear();
    let mut run = lane_run("capped", T0);
    for t in &mut run.scenario.tasks {
        t.max_parallel = Some(1);
    }
    db.runs.insert("capped".into(), run);
    let first = acquired(&decide(&mut db, &cfg, T0));
    assert_eq!(
        first,
        vec![("capped".to_string(), 3001)],
        "one lane at a time"
    );
    // Nothing more while that lane holds its VM...
    assert!(acquired(&plan(&db, &cfg, T0 + 1, &none())).is_empty());
    // ...and the next lane starts once it is done.
    result(&mut db, "capped", 0, "id-a");
    decide(&mut db, &cfg, T0 + 2); // releases 3001
    apply(
        &mut db,
        &cfg,
        Outcome::Stopped {
            vmid: 3001,
            result: Ok(()),
        },
        T0 + 3,
    );
    assert_eq!(
        acquired(&plan(&db, &cfg, T0 + 4, &none())),
        vec![("capped".to_string(), 3002)]
    );
}

#[test]
fn max_vms_limits_the_live_leases_of_all_runs_together() {
    let mut cfg = cfg();
    cfg.max_vms = Some(1);
    let mut db = db_two_phase();
    db.runs.clear();
    db.runs.insert("one".into(), lane_run("one", T0));
    db.runs.insert("two".into(), lane_run("two", T0 + 1));
    let leased = acquired(&plan(&db, &cfg, T0, &none()));
    assert_eq!(leased, vec![("one".to_string(), 3001)], "{leased:?}");
    cfg.max_vms = Some(3);
    let leased = acquired(&plan(&db, &cfg, T0, &none()));
    assert_eq!(
        leased.len(),
        2,
        "both lanes of the older run, none left for the newer: {leased:?}"
    );
    cfg.max_vms = None;
    assert_eq!(
        acquired(&plan(&db, &cfg, T0, &none())).len(),
        2,
        "the pool has two Windows VMs"
    );
}

#[test]
fn a_scene_gets_all_its_vms_at_once_or_none() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.clear();
    db.runs.insert("old".into(), broadcast_run("old", T0));
    db.runs.insert("new".into(), broadcast_run("new", T0 + 1));
    // The older run gets both VMs; the newer gets none, not one of them.
    let d = plan(&db, &cfg, T0, &none());
    let leased: Vec<(&str, u32)> = d
        .iter()
        .filter_map(|d| match d {
            Decision::Acquire { vmid, run_id, .. } => Some((run_id.as_str(), *vmid)),
            _ => None,
        })
        .collect();
    assert_eq!(leased, vec![("old", 3001), ("old", 3002)]);

    // With 3001 busy elsewhere, the older run waits holding nothing, and keeps 3002
    // from the newer one.
    db.vm_leases.insert(
        3001,
        VmLease {
            run_id: "third".into(),
            binding_key: "scene:0".into(),
            state: LeaseState::Bound,
            ..Default::default()
        },
    );
    db.runs.insert(
        "third".into(),
        run_with("third", vec![task(0, 0, 0, "scene:0", true)]),
    );
    let d = plan(&db, &cfg, T0, &none());
    assert!(
        !d.iter().any(|d| matches!(d, Decision::Acquire { .. })),
        "{d:?}"
    );
}

#[test]
fn a_run_holding_part_of_its_scene_is_completed_first() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.clear();
    db.runs.insert("old".into(), broadcast_run("old", T0));
    db.runs.insert("new".into(), broadcast_run("new", T0 + 1));
    db.vm_leases.insert(
        3001,
        VmLease {
            run_id: "new".into(),
            binding_key: "scene:0:agent:id-a".into(),
            state: LeaseState::Bound,
            agent_id: Some("id-a".into()),
            ..Default::default()
        },
    );
    db.agents
        .insert("id-a".into(), agent("id-a", "win-a", Os::Windows));
    let d = plan(&db, &cfg, T0, &none());
    assert_eq!(
        d,
        vec![Decision::Acquire {
            vmid: 3002,
            run_id: "new".into(),
            binding_key: "scene:0:agent:id-b".into(),
            scene_id: 0
        }]
    );
}

#[test]
fn a_lease_held_past_the_maximum_fails_the_scene_and_frees_the_vm() {
    let mut cfg = cfg();
    cfg.max_lease = Some(Duration::from_secs(3600));
    let mut db = db_two_phase();
    decide(&mut db, &cfg, T0);
    apply(
        &mut db,
        &cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    let a = agent("id-a", "win-a", Os::Windows);
    db.agents.insert(a.id.clone(), a.clone());
    on_agent_registered(&mut db, &cfg, &a, T0);
    assert!(plan(&db, &cfg, T0 + 3_599_999, &none()).is_empty());
    let d = decide(&mut db, &cfg, T0 + 3_600_000);
    assert!(
        matches!(&d[..], [Decision::Fail { vmid: 3001, .. }]),
        "{d:?}"
    );
    assert!(error_of(&db, RUN, 0)
        .unwrap()
        .contains("MOXIDIZE_PROXMOX_MAX_LEASE"));
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Releasing);
}

/// How long a bound agent may be gone before its lease can move: half the agent
/// timeout.
const GRACE_MS: i64 = TIMEOUT_MS / 2;

/// The two-phase run bound to a connected `id-a`, which holds task 0.
fn db_bound_to_id_a(cfg: &PoolConfig) -> Database {
    let mut db = db_two_phase();
    decide(&mut db, cfg, T0);
    apply(
        &mut db,
        cfg,
        Outcome::ResetDone {
            vmid: 3001,
            result: Ok(()),
        },
        T0,
    );
    let a = agent("id-a", "win-a", Os::Windows);
    db.agents.insert(a.id.clone(), a.clone());
    on_agent_registered(&mut db, cfg, &a, T0);
    db.agent_last_seen.insert("id-a".into(), T0);
    db.runs
        .get_mut(RUN)
        .unwrap()
        .reserved_tasks
        .insert(0, "id-a".into());
    db
}

fn owner_of_task_0(db: &Database) -> Option<&str> {
    db.runs[RUN].reserved_tasks.get(&0).map(String::as_str)
}

#[test]
fn a_rival_never_inherits_the_lease_even_when_the_bound_agent_drops() {
    let cfg = cfg();
    let mut db = db_bound_to_id_a(&cfg);
    // A second machine claims WIN-A while id-a is connected: a rival.
    let rival = agent("rival", "WIN-A", Os::Windows);
    db.agents.insert(rival.id.clone(), rival.clone());
    on_agent_registered(&mut db, &cfg, &rival, T0 + 1);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    // id-a drops (an agent restart, a reboot by an install)...
    db.agents.remove("id-a");
    for now in [T0 + 2, T0 + GRACE_MS, T0 + TIMEOUT_MS - 1] {
        let d = plan(&db, &cfg, now, &none());
        assert!(
            !d.iter().any(|d| matches!(d, Decision::Rebind { .. })),
            "{now}: {d:?}"
        );
    }
    // ...the rival registering again changes nothing either...
    on_agent_registered(&mut db, &cfg, &rival, T0 + GRACE_MS + 1);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    assert_eq!(owner_of_task_0(&db), Some("id-a"));
    // ...and the real agent comes back to its lease and its task.
    let a = agent("id-a", "win-a", Os::Windows);
    db.agents.insert(a.id.clone(), a.clone());
    on_agent_registered(&mut db, &cfg, &a, T0 + GRACE_MS + 2);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    assert_eq!(owner_of_task_0(&db), Some("id-a"));
}

#[test]
fn a_short_drop_of_the_bound_agent_does_not_move_the_lease() {
    let cfg = cfg();
    let mut db = db_bound_to_id_a(&cfg);
    db.agents.remove("id-a");
    // A new identity with the VM's hostname appears right away.
    let newcomer = agent("newcomer", "win-a", Os::Windows);
    db.agents.insert(newcomer.id.clone(), newcomer.clone());
    on_agent_registered(&mut db, &cfg, &newcomer, T0 + 1);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    assert!(plan(&db, &cfg, T0 + GRACE_MS - 1, &none()).is_empty());
    assert_eq!(owner_of_task_0(&db), Some("id-a"));
}

#[test]
fn a_vm_that_re_enrolled_takes_its_lease_over_after_the_grace_period() {
    let cfg = cfg();
    let mut db = db_bound_to_id_a(&cfg);
    db.agents.remove("id-a");
    let new_id = agent("id-a-new", "WIN-A", Os::Windows);
    db.agents.insert(new_id.id.clone(), new_id.clone());
    on_agent_registered(&mut db, &cfg, &new_id, T0 + 10);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    let d = decide(&mut db, &cfg, T0 + GRACE_MS);
    assert_eq!(
        d,
        vec![Decision::Rebind {
            vmid: 3001,
            agent_id: "id-a-new".into()
        }]
    );
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a-new"));
    assert_eq!(owner_of_task_0(&db), Some("id-a-new"));
}

#[test]
fn an_unfit_successor_of_a_bound_lease_is_ignored_not_a_silent_release() {
    let cfg = cfg();
    let mut db = db_bound_to_id_a(&cfg);
    db.agents.remove("id-a");
    let linux = agent("lnx", "win-a", Os::Linux);
    db.agents.insert(linux.id.clone(), linux.clone());
    on_agent_registered(&mut db, &cfg, &linux, T0 + GRACE_MS + 1);
    let d = decide(&mut db, &cfg, T0 + GRACE_MS + 2);
    assert!(
        !d.iter().any(|d| matches!(d, Decision::Rebind { .. })),
        "{d:?}"
    );
    assert_eq!(db.vm_leases[&3001].state, LeaseState::Bound);
    assert_eq!(bound_agent(&db, RUN, "scene:0"), Some("id-a"));
    assert_eq!(owner_of_task_0(&db), Some("id-a"));
    // Nobody fit came back: the silence timeout ends the scene, as before.
    let d = decide(&mut db, &cfg, T0 + TIMEOUT_MS);
    assert!(
        matches!(&d[..], [Decision::Fail { vmid: 3001, .. }]),
        "{d:?}"
    );
}

#[test]
fn a_waiting_run_keeps_the_vm_it_waits_for_from_younger_runs() {
    let cfg = cfg();
    let mut db = db_two_phase();
    db.runs.clear();
    db.runs.insert("old".into(), broadcast_run("old", T0));
    // A younger run that could use either Windows VM.
    let mut young = run_with("young", vec![task(0, 0, 0, "scene:0", true)]);
    young.created_at = T0 + 1;
    db.runs.insert("young".into(), young);
    db.runs.insert(
        "third".into(),
        run_with("third", vec![task(0, 0, 0, "scene:0", true)]),
    );
    db.vm_leases.insert(
        3001,
        VmLease {
            run_id: "third".into(),
            binding_key: "scene:0".into(),
            state: LeaseState::Bound,
            agent_id: Some("id-a".into()),
            ..Default::default()
        },
    );
    db.agents
        .insert("id-a".into(), agent("id-a", "win-a", Os::Windows));
    // `old` waits for 3001 and claims 3002: `young` must not take it.
    let d = plan(&db, &cfg, T0, &none());
    assert!(
        !d.iter().any(|d| matches!(d, Decision::Acquire { .. })),
        "{d:?}"
    );
}

#[test]
fn a_lease_saved_without_its_acquisition_time_can_still_expire() {
    let mut cfg = cfg();
    cfg.max_lease = Some(Duration::from_secs(3600));
    let mut db = db_bound_to_id_a(&cfg);
    db.vm_leases.get_mut(&3001).unwrap().acquired_at = 0;
    recover(&mut db, &cfg, T0 + 5);
    assert_eq!(db.vm_leases[&3001].acquired_at, T0 + 5);
    db.agent_last_seen.insert("id-a".into(), T0 + 3_600_000);
    let d = plan(&db, &cfg, T0 + 5 + 3_600_000, &none());
    assert!(
        matches!(&d[..], [Decision::Fail { vmid: 3001, .. }]),
        "{d:?}"
    );
}

struct PanickingBackend;

#[async_trait]
impl VmBackend for PanickingBackend {
    async fn reset_and_start(&self, _vmid: u32, _snapshot: &str) -> Result<(), BackendError> {
        panic!("backend bug");
    }
    async fn stop(&self, _vmid: u32) -> Result<(), BackendError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_panicking_hypervisor_call_does_not_leave_the_vm_in_flight_forever() {
    let db = Arc::new(Mutex::new(db_two_phase()));
    let driver = PoolDriver::new(Arc::new(cfg()), Arc::new(PanickingBackend), db.clone());
    for h in driver.tick() {
        assert!(h.await.is_err(), "the call panicked");
    }
    assert!(driver.in_flight.lock().unwrap().is_empty());
    // The lease is still resetting with nothing in flight: the next round retries.
    let d = plan(&db.lock().unwrap(), &cfg(), T0, &none());
    assert_eq!(d, vec![Decision::Reset { vmid: 3001 }]);
}
