//! `requires_fresh_machine` scenes served by the snapshot VM pool, through the
//! service the agents talk to, with a fake hypervisor. Each of the first tests
//! reproduces a way fresh scenes used to deadlock.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use moxidize_core::{
    action::TestActionType,
    api::agent::{AgentCapabilities, AgentRole, ConnectAgent, Os, VmTemplate},
    scenario::TestScenario,
    tasks::{AgentTask, AgentTaskResult},
};

use super::{ProductionService, ServerServices};
use crate::{
    repository::memory::{Database, MemoryRepository, PendingSpawnRequest, RunState},
    services::vm_pool::{
        self,
        tests::{agent, cfg},
        BackendError, LeaseState, PoolDriver, VmBackend,
    },
};

/// One scene, two phases, on a fresh Windows machine.
const FRESH_TWO_PHASES: &str = r#"
name: fresh-two
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes:
  - name: clean machine
    execution:
      os: Windows
      requires_fresh_machine: true
    phases:
      - Wait
      - Wait
"#;

/// The same with a preparation task after the first phase and a cleanup.
const FRESH_WITH_PREPARATION: &str = r#"
name: fresh-prep
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation:
  after_first:
    actions: [Wait]
  cleanup:
    actions: [CleanTmpFolder]
scenes:
  - name: clean machine
    execution:
      os: Windows
      requires_fresh_machine: true
    phases:
      - Wait
      - Wait
"#;

/// Every Windows machine, each on a fresh VM.
const FRESH_BROADCAST: &str = r#"
name: fresh-broadcast
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
machine_profiles:
  all_windows:
    strategy: broadcast
    environments:
      - os: Windows
scenes:
  - name: matrix
    execution:
      targets: all_windows
      requires_fresh_machine: true
    phases:
      - Wait
"#;

/// Plain work any Windows agent may do.
const PLAIN: &str = r#"
name: plain
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes:
  - name: anywhere
    execution:
      os: Windows
    phases:
      - Wait
"#;

struct Recorder {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl VmBackend for Recorder {
    async fn reset_and_start(&self, vmid: u32, snapshot: &str) -> Result<(), BackendError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("reset {vmid} {snapshot}"));
        Ok(())
    }
    async fn stop(&self, vmid: u32) -> Result<(), BackendError> {
        self.calls.lock().unwrap().push(format!("stop {vmid}"));
        Ok(())
    }
}

struct Fx {
    service: ProductionService,
    db: Arc<Mutex<Database>>,
    driver: Option<PoolDriver>,
    backend: Arc<Recorder>,
}

impl Fx {
    /// With `pool`, the three pool VMs (win-a, win-b: Windows; lnx-c: Linux) are known
    /// from earlier registrations but stopped. A fixed Windows agent `fixed` is
    /// connected either way.
    fn new(pool: bool) -> Fx {
        let fx = Fx::bare(pool);
        fx.connect(agent("fixed", "fixed-host", Os::Windows));
        fx
    }

    /// Like [`Fx::new`] without the fixed agent.
    fn bare(pool: bool) -> Fx {
        let db = Arc::new(Mutex::new(Database::default()));
        for yaml in [
            FRESH_TWO_PHASES,
            FRESH_WITH_PREPARATION,
            FRESH_BROADCAST,
            PLAIN,
        ] {
            let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
            db.lock().unwrap().scenarios.insert(s.name.clone(), s);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let mut service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
        let backend = Arc::new(Recorder {
            calls: Mutex::default(),
        });
        let mut driver = None;
        if pool {
            let cfg = Arc::new(cfg());
            service = service.with_vm_pool(cfg.clone());
            driver = Some(PoolDriver::new(cfg, backend.clone(), db.clone()));
            let mut guard = db.lock().unwrap();
            for (id, host, os) in [
                ("id-a", "win-a", Os::Windows),
                ("id-b", "win-b", Os::Windows),
                ("id-c", "lnx-c", Os::Linux),
            ] {
                guard
                    .registered_agents
                    .insert(id.into(), agent(id, host, os));
            }
        }
        Fx {
            service,
            db,
            driver,
            backend,
        }
    }

    fn add_scenario(&self, yaml: &str) {
        let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
        self.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    }

    fn connect_spawner(&self) {
        self.connect(ConnectAgent {
            role: AgentRole::VmSpawner,
            capabilities: AgentCapabilities {
                vm_templates: vec![VmTemplate {
                    id: "win".into(),
                    os: Os::Windows,
                    tags: Vec::new(),
                }],
                ..Default::default()
            },
            ..agent("spawner", "spawner-host", Os::Windows)
        });
    }

    fn connect(&self, a: ConnectAgent) {
        let id = a.id.clone();
        self.service.register_new_agent(a);
        self.service.record_agent_heartbeat(&id);
    }

    async fn tick(&self) {
        for h in self.driver.as_ref().expect("pool").tick() {
            h.await.unwrap();
        }
    }

    fn calls(&self) -> Vec<String> {
        self.backend.calls.lock().unwrap().clone()
    }

    fn next(&self, agent: &str) -> Option<AgentTask> {
        self.service.get_next_task_for_agent(agent)
    }

    fn complete(&self, task: AgentTask, agent: &str) {
        let mut r = AgentTaskResult::from(task);
        r.agent = agent.into();
        self.service.set_task_as_executed(r);
    }

    /// Runs every task `agent` gets, returning their ids.
    fn drain(&self, agent: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        while let Some(t) = self.next(agent) {
            ids.push(t.id);
            self.complete(t, agent);
        }
        ids
    }

    fn state(&self, run: &str) -> RunState {
        self.db.lock().unwrap().runs[run].run_state.clone()
    }

    fn lease_state(&self, vmid: u32) -> Option<LeaseState> {
        self.db
            .lock()
            .unwrap()
            .vm_leases
            .get(&vmid)
            .map(|l| l.state.clone())
    }
}

// ── Deadlocks ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn deadlock_one_vm_per_phase_a_fresh_scene_gets_one_vm_for_all_its_phases() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    assert_eq!(fx.calls(), vec!["reset 3001 Init"]);
    // The fixed agent never gets fresh work.
    assert!(fx.next("fixed").is_none());

    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    assert_eq!(fx.lease_state(3001), Some(LeaseState::Bound));
    let first = fx.next("id-a").expect("phase 1 goes to the leased VM");
    assert_eq!(first.phase_index, 0);
    fx.complete(first, "id-a");
    fx.tick().await;
    let second = fx.next("id-a").expect("phase 2 goes to the same VM");
    assert_eq!(second.phase_index, 1);
    fx.complete(second, "id-a");
    assert_eq!(fx.state(&run), RunState::Completed);

    fx.tick().await;
    assert_eq!(fx.calls(), vec!["reset 3001 Init", "stop 3001"]);
    assert_eq!(fx.lease_state(3001), None);
}

#[tokio::test]
async fn deadlock_scene_preparation_no_longer_binds_the_scene_to_a_fixed_agent() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-prep".into(), None)
        .unwrap();
    {
        let db = fx.db.lock().unwrap();
        assert!(
            db.runs[&run]
                .scenario
                .tasks
                .iter()
                .all(|t| t.requires_fresh_machine),
            "preparation and cleanup tasks follow the scene's fresh flag"
        );
    }
    assert!(
        fx.next("fixed").is_none(),
        "the after_first task must not bind scene:0 to the fixed agent"
    );
    fx.tick().await;
    fx.connect(agent("id-a", "win-a", Os::Windows));
    let done = fx.drain("id-a");
    assert_eq!(
        done.len(),
        4,
        "two phases, after_first and cleanup: {done:?}"
    );
    assert_eq!(fx.state(&run), RunState::Completed);
    assert!(fx.next("fixed").is_none());
}

#[tokio::test]
async fn deadlock_broadcast_fresh_leases_one_vm_per_target() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-broadcast".into(), None)
        .unwrap();
    {
        let db = fx.db.lock().unwrap();
        let mut targets: Vec<String> = db.runs[&run]
            .scenario
            .tasks
            .iter()
            .filter_map(|t| t.required_agent_id.clone())
            .collect();
        targets.sort();
        assert_eq!(
            targets,
            vec!["id-a", "id-b"],
            "one copy per Windows pool VM, none for the fixed agent"
        );
    }
    {
        // The pool VMs have been stopped for long: the stale-agent reaper must not
        // unpin the copies from them.
        let mut db = fx.db.lock().unwrap();
        for id in ["id-a", "id-b", "id-c"] {
            db.agent_last_seen.insert(id.into(), 1);
        }
        super::lifecycle::evict_stale_agents(&mut db, Some(&cfg()));
        let keys: Vec<&str> = db.runs[&run]
            .scenario
            .tasks
            .iter()
            .map(|t| t.binding_key.as_str())
            .collect();
        assert_eq!(keys, vec!["scene:0:agent:id-a", "scene:0:agent:id-b"]);
    }
    fx.tick().await;
    let mut calls = fx.calls();
    calls.sort();
    assert_eq!(calls, vec!["reset 3001 Init", "reset 3002 Init"]);
    fx.connect(agent("id-a", "win-a", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));
    assert_eq!(fx.drain("id-a").len(), 1);
    assert_eq!(fx.drain("id-b").len(), 1);
    assert_eq!(fx.state(&run), RunState::Completed);
    fx.tick().await;
    assert_eq!(
        fx.calls().iter().filter(|c| c.starts_with("stop")).count(),
        2
    );
}

#[test]
fn deadlock_broadcast_fresh_without_a_pool_is_refused_at_start() {
    let fx = Fx::new(false);
    let err = fx
        .service
        .start_scenario_with_lab("fresh-broadcast".into(), None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("matrix"), "{err}");
    assert!(err.contains("requires_fresh_machine"), "{err}");
    assert!(err.contains("--ignore-fresh"), "{err}");
    // A single fresh machine still goes through the VmSpawner path.
    assert!(fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .is_ok());
}

#[tokio::test]
async fn deadlock_a_reconnecting_agent_does_not_steal_fresh_work_from_the_pool() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    // A spawn left over from before the pool was configured.
    fx.db
        .lock()
        .unwrap()
        .runs
        .get_mut(&run)
        .unwrap()
        .pending_spawns
        .insert(
            0,
            PendingSpawnRequest {
                task_id: 0,
                spawn_task_id: 1_000_000_000,
                spawner_id: "spawner".into(),
                template_id: "win".into(),
                required_os: Some(Os::Windows),
                created_at: crate::utils::now_milliseconds(),
            },
        );
    // The fixed agent reconnects, and a brand new one enrolls.
    fx.connect(agent("fixed", "fixed-host", Os::Windows));
    fx.connect(agent("newcomer", "new-host", Os::Windows));
    {
        let db = fx.db.lock().unwrap();
        assert!(
            db.runs[&run].reserved_tasks.is_empty(),
            "{:?}",
            db.runs[&run].reserved_tasks
        );
    }
    assert!(fx.next("fixed").is_none());
    assert!(fx.next("newcomer").is_none());
    // And a VmSpawner is not asked for a VM while a pool serves fresh scenes.
    fx.connect(ConnectAgent {
        role: AgentRole::VmSpawner,
        capabilities: AgentCapabilities {
            vm_templates: vec![VmTemplate {
                id: "win".into(),
                os: Os::Windows,
                tags: Vec::new(),
            }],
            ..Default::default()
        },
        ..agent("spawner", "spawner-host", Os::Windows)
    });
    assert!(fx.next("spawner").is_none());
}

// ── Isolation ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_pool_agent_only_gets_the_work_of_its_own_lease() {
    let fx = Fx::new(true);
    let plain = fx
        .service
        .start_scenario_with_lab("plain".into(), None)
        .unwrap();
    // Connected, but not leased: no work at all, not even plain work.
    fx.connect(agent("id-b", "win-b", Os::Windows));
    assert!(fx.next("id-b").is_none());

    let fresh = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    fx.connect(agent("id-a", "win-a", Os::Windows));
    let mine = fx.drain("id-a");
    assert_eq!(mine.len(), 2);
    assert_eq!(fx.state(&fresh), RunState::Completed);
    assert_eq!(
        fx.state(&plain),
        RunState::Running,
        "the pool VM left it alone"
    );
    assert!(fx.next("id-b").is_none());
    assert_eq!(fx.drain("fixed").len(), 1);
    assert_eq!(fx.state(&plain), RunState::Completed);
}

#[tokio::test]
async fn an_ignore_fresh_run_leases_nothing_and_uses_the_fixed_agents() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_ignoring_fresh("fresh-two".into(), None, vec![])
        .unwrap();
    fx.tick().await;
    assert!(fx.calls().is_empty());
    assert_eq!(fx.drain("fixed").len(), 2);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[tokio::test]
async fn stopping_the_run_releases_the_vm_and_the_next_run_rolls_it_back() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    fx.connect(agent("id-a", "win-a", Os::Windows));
    let t = fx.next("id-a").unwrap();
    fx.service.stop_run(&run).unwrap();
    // The answer of a task of a stopped run changes nothing.
    fx.complete(t, "id-a");
    fx.tick().await;
    assert_eq!(fx.calls(), vec!["reset 3001 Init", "stop 3001"]);
    assert_eq!(fx.lease_state(3001), None);

    fx.service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    assert_eq!(
        fx.calls(),
        vec!["reset 3001 Init", "stop 3001", "reset 3001 Init"]
    );
}

#[tokio::test]
async fn a_lab_slot_only_a_stopped_pool_vm_fills_still_lets_the_run_start() {
    let fx = Fx::new(true);
    let mut s: TestScenario = serde_yaml::from_str(FRESH_TWO_PHASES).unwrap();
    s.name = "fresh-linux-lab".into();
    s.scenes[0].execution.os = Some(Os::Linux);
    s.laboratories = vec![moxidize_core::scenario::LaboratoryConfig {
        id: "lab".into(),
        agents: vec![moxidize_core::scenario::LaboratoryAgentSlot {
            role: AgentRole::RunExecutor,
            os: Some(Os::Linux),
            required: true,
            ..Default::default()
        }],
        ..Default::default()
    }];
    fx.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-linux-lab".into(), Some("lab".into()))
        .expect("lnx-c is registered, only stopped");
    fx.tick().await;
    assert_eq!(fx.calls(), vec!["reset 3003 Init"]);
    fx.connect(agent("id-c", "lnx-c", Os::Linux));
    assert_eq!(fx.drain("id-c").len(), 2);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[tokio::test]
async fn pool_vms_and_their_waiting_tasks_survive_the_lifecycle_reapers() {
    let fx = Fx::new(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    let cfg = cfg();
    {
        let mut db = fx.db.lock().unwrap();
        // Long ago: the run is past the unmatched-task timeout and the pool agents
        // have not been seen for days (their VMs were stopped).
        db.runs.get_mut(&run).unwrap().created_at = 1;
        for id in ["id-a", "id-b", "id-c"] {
            db.agent_last_seen.insert(id.into(), 1);
        }
        super::lifecycle::expire_unmatched_tasks(&mut db, Some(&cfg));
        super::lifecycle::evict_stale_agents(&mut db, Some(&cfg));
        super::lifecycle::prune_stale_registered_agents(&mut db, Some(&cfg));
        assert!(db.runs[&run].state.is_empty(), "no task was failed");
        assert!(db.registered_agents.contains_key("id-b"));
    }
    fx.connect(agent("id-a", "win-a", Os::Windows));
    assert_eq!(fx.drain("id-a").len(), 2);
}

// ── Without a pool nothing changes ───────────────────────────────────────────

#[test]
fn without_a_pool_fresh_work_still_goes_through_the_vm_spawner() {
    let fx = Fx::new(false);
    assert!(fx.service.vm_pool().is_none());
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    // A fixed agent never takes fresh work...
    assert!(fx.next("fixed").is_none());
    // ...a VmSpawner is asked for a VM...
    fx.connect(ConnectAgent {
        role: AgentRole::VmSpawner,
        capabilities: AgentCapabilities {
            vm_templates: vec![VmTemplate {
                id: "win".into(),
                os: Os::Windows,
                tags: Vec::new(),
            }],
            ..Default::default()
        },
        ..agent("spawner", "spawner-host", Os::Windows)
    });
    let spawn = fx.next("spawner").expect("a SpawnVm task");
    assert_eq!(spawn.action, TestActionType::SpawnVm);
    // ...and the next new executor gets the task, as before.
    fx.connect(agent("spawned", "spawned-vm", Os::Windows));
    let db = fx.db.lock().unwrap();
    assert_eq!(
        db.runs[&run].reserved_tasks.get(&0).map(String::as_str),
        Some("spawned")
    );
    assert!(db.vm_leases.is_empty());
}

#[test]
fn the_pool_helpers_see_registered_but_stopped_vms() {
    let fx = Fx::new(true);
    let db = fx.db.lock().unwrap();
    let agents = vm_pool::pool_agents(&db, &cfg());
    assert_eq!(
        agents.keys().cloned().collect::<Vec<_>>(),
        vec!["id-a", "id-b", "id-c"]
    );
}

#[test]
fn a_result_settles_the_run_it_names_when_another_run_has_the_same_task_id_reserved() {
    let fx = Fx::new(false);
    fx.connect(agent("other", "other-host", Os::Windows));
    let first = fx
        .service
        .start_scenario_with_lab("plain".into(), None)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let second = fx
        .service
        .start_scenario_with_lab("plain".into(), None)
        .unwrap();
    assert!(
        first < second,
        "the run listed first holds the same task id"
    );
    let mut tasks = vec![
        ("fixed", fx.next("fixed").unwrap()),
        ("other", fx.next("other").unwrap()),
    ];
    assert!(tasks.iter().all(|(_, t)| t.id == 0));
    tasks.sort_by(|a, b| b.1.run_id.cmp(&a.1.run_id));
    let (agent_second, task_second) = tasks.remove(0);
    let (agent_first, task_first) = tasks.remove(0);
    assert_eq!(task_second.run_id, second);
    fx.complete(task_second, agent_second);
    assert_eq!(fx.state(&second), RunState::Completed);
    assert_eq!(fx.state(&first), RunState::Running);
    fx.complete(task_first, agent_first);
    assert_eq!(fx.state(&first), RunState::Completed);
}

// ── Without a pool the VmSpawner path behaves as before the pool existed ──────

/// A fresh singleton scene with every kind of preparation task and a cleanup.
const FRESH_ALL_PREPARATION: &str = r#"
name: fresh-all-prep
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation:
  before: {actions: [Wait]}
  before_phase: {actions: [Wait]}
  after_first: {actions: [Wait]}
  after: {actions: [Wait]}
  cleanup: {actions: [CleanTmpFolder]}
scenes:
  - name: clean machine
    execution:
      os: Windows
      requires_fresh_machine: true
    phases:
      - Wait
"#;

/// One phase and a cleanup, as the reviewer's reproduction.
const FRESH_ONE_PHASE_CLEANUP: &str = r#"
name: fresh-one-cleanup
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation:
  cleanup: {actions: [CleanTmpFolder]}
scenes:
  - name: clean machine
    execution:
      os: Windows
      requires_fresh_machine: true
    phases:
      - Wait
"#;

/// Spawner, one spawned VM, the run to the end: the ids the VM ran.
fn spawned_vm_runs(fx: &Fx, scenario: &str) -> (String, Vec<u32>) {
    let run = fx
        .service
        .start_scenario_with_lab(scenario.into(), None)
        .unwrap();
    fx.connect_spawner();
    let spawn = fx.next("spawner").expect("a SpawnVm task");
    assert_eq!(spawn.action, TestActionType::SpawnVm);
    fx.connect(agent("spawned", "spawned-vm", Os::Windows));
    (run, fx.drain("spawned"))
}

#[test]
fn without_a_pool_the_cleanup_of_a_fresh_scene_still_runs_on_the_spawned_vm() {
    let fx = Fx::bare(false);
    fx.add_scenario(FRESH_ONE_PHASE_CLEANUP);
    let (run, ids) = spawned_vm_runs(&fx, "fresh-one-cleanup");
    // What 73158e9 dispatched: the phase, then the cleanup; the run completes.
    assert_eq!(ids, vec![0, 1]);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[test]
fn without_a_pool_every_preparation_task_of_a_fresh_scene_runs_as_before() {
    let fx = Fx::bare(false);
    fx.add_scenario(FRESH_ALL_PREPARATION);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-all-prep".into(), None)
        .unwrap();
    {
        // As at 73158e9: only the phases carry the flag.
        let db = fx.db.lock().unwrap();
        for t in &db.runs[&run].scenario.tasks {
            assert_eq!(t.requires_fresh_machine, !t.preparation, "{t:?}");
        }
    }
    fx.service.stop_run(&run).unwrap();
    let (run, ids) = spawned_vm_runs(&fx, "fresh-all-prep");
    // Exactly what 73158e9 dispatched to the spawned VM (measured on that commit).
    assert_eq!(ids, vec![1, 2, 3, 0, 4, 5]);
    assert_eq!(fx.state(&run), RunState::Completed);
}

// ── Pool: lease contention and ownership ─────────────────────────────────────

/// Two fresh Broadcast runs over the same two VMs: neither may hold one VM and wait
/// for the other forever.
#[tokio::test]
async fn two_broadcast_runs_do_not_deadlock_over_the_pool_vms() {
    let fx = Fx::bare(true);
    let older = fx
        .service
        .start_scenario_with_lab("fresh-broadcast".into(), None)
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let newer = fx
        .service
        .start_scenario_with_lab("fresh-broadcast".into(), None)
        .unwrap();
    {
        // The interleaving the reviewer found: the newer run already holds VM 3001.
        let mut db = fx.db.lock().unwrap();
        let cfg = cfg();
        let key = db.runs[&newer]
            .scenario
            .tasks
            .iter()
            .find(|t| t.required_agent_id.as_deref() == Some("id-a"))
            .unwrap()
            .binding_key
            .clone();
        vm_pool::apply(
            &mut db,
            &cfg,
            vm_pool::Outcome::Decided(vm_pool::Decision::Acquire {
                vmid: 3001,
                run_id: newer.clone(),
                binding_key: key,
                scene_id: 0,
            }),
            crate::utils::now_milliseconds(),
        );
    }
    fx.tick().await;
    {
        let db = fx.db.lock().unwrap();
        let held: Vec<(&u32, &str)> = db
            .vm_leases
            .iter()
            .map(|(v, l)| (v, l.run_id.as_str()))
            .collect();
        assert!(
            held.iter().all(|(_, r)| *r == newer),
            "the older run must not take 3002 while 3001 is the newer run's: {held:?}"
        );
    }
    fx.connect(agent("id-a", "win-a", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));
    fx.drain("id-a");
    fx.drain("id-b");
    assert_eq!(fx.state(&newer), RunState::Completed);
    for _ in 0..3 {
        fx.tick().await;
    }
    fx.connect(agent("id-a", "win-a", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));
    fx.drain("id-a");
    fx.drain("id-b");
    assert_eq!(fx.state(&older), RunState::Completed);
}

#[tokio::test]
async fn another_agent_with_the_vm_hostname_does_not_take_a_bound_lease() {
    let fx = Fx::bare(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    fx.connect(agent("id-a", "win-a", Os::Windows));
    let t = fx.next("id-a").unwrap();
    // While id-a is connected and holds a task, intruders claim its hostname, in
    // another case and in the very same spelling.
    fx.connect(agent("intruder", "WIN-A", Os::Windows));
    fx.connect(agent("intruder-2", "win-a", Os::Windows));
    {
        let db = fx.db.lock().unwrap();
        assert_eq!(vm_pool::bound_agent(&db, &run, "scene:0"), Some("id-a"));
        assert_eq!(
            db.runs[&run].reserved_tasks.get(&t.id).map(String::as_str),
            Some("id-a")
        );
    }
    assert!(fx.next("intruder").is_none());
    assert!(fx.next("intruder-2").is_none());
    {
        let db = fx.db.lock().unwrap();
        assert_eq!(db.runs[&run].scene_agents["scene:0"], "id-a");
    }
    fx.complete(t, "id-a");
    fx.service.unregister_agent("intruder");
    fx.service.unregister_agent("intruder-2");
    // Once id-a has been gone longer than the grace period, the VM coming back under
    // a new id (not one of the rivals) does take over.
    fx.service.unregister_agent("id-a");
    {
        let mut db = fx.db.lock().unwrap();
        let long_ago = crate::utils::now_milliseconds() - 3_600_000;
        db.agent_last_seen.insert("id-a".into(), long_ago);
        db.vm_leases.get_mut(&3001).unwrap().since = long_ago;
    }
    fx.connect(agent("id-a-new", "win-a", Os::Windows));
    let db = fx.db.lock().unwrap();
    assert_eq!(vm_pool::bound_agent(&db, &run, "scene:0"), Some("id-a-new"));
}

#[test]
fn a_fresh_broadcast_with_no_registered_pool_vm_is_refused_not_run_on_one_vm() {
    let fx = Fx::new(true);
    {
        let mut db = fx.db.lock().unwrap();
        db.registered_agents.retain(|id, _| id == "fixed");
    }
    let err = fx
        .service
        .start_scenario_with_lab("fresh-broadcast".into(), None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("'matrix'"), "{err}");
    assert!(err.contains("never registered: 3001:WIN-A"), "{err}");
}

#[test]
fn a_plain_broadcast_never_lands_on_a_pool_vm_whatever_its_agent_id() {
    let fx = Fx::new(true);
    let mut s: TestScenario = serde_yaml::from_str(FRESH_BROADCAST).unwrap();
    s.name = "plain-broadcast".into();
    s.scenes[0].execution.requires_fresh_machine = false;
    fx.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    // Two identities connected with one pool VM's hostname.
    fx.connect(agent("id-a", "win-a", Os::Windows));
    fx.connect(agent("id-a2", "WIN-A", Os::Windows));
    let run = fx
        .service
        .start_scenario_with_lab("plain-broadcast".into(), None)
        .unwrap();
    let db = fx.db.lock().unwrap();
    let targets: Vec<Option<String>> = db.runs[&run]
        .scenario
        .tasks
        .iter()
        .map(|t| t.required_agent_id.clone())
        .collect();
    assert_eq!(targets, vec![Some("fixed".to_string())]);
}

#[tokio::test]
async fn a_brief_drop_of_the_bound_agent_keeps_its_lease_and_reservations() {
    let fx = Fx::bare(true);
    let run = fx
        .service
        .start_scenario_with_lab("fresh-two".into(), None)
        .unwrap();
    fx.tick().await;
    fx.connect(agent("id-a", "win-a", Os::Windows));
    let t = fx.next("id-a").unwrap();
    // A rival claims the hostname while id-a is connected.
    fx.connect(agent("rival", "win-a", Os::Windows));
    // id-a restarts; meanwhile the rival reconnects and a brand new identity enrolls.
    fx.service.unregister_agent("id-a");
    fx.connect(agent("rival", "win-a", Os::Windows));
    fx.connect(agent("newcomer", "WIN-A", Os::Windows));
    fx.connect(agent("newcomer-2", "win-a", Os::Windows));
    fx.tick().await;
    {
        let db = fx.db.lock().unwrap();
        assert_eq!(vm_pool::bound_agent(&db, &run, "scene:0"), Some("id-a"));
        assert_eq!(
            db.runs[&run].reserved_tasks.get(&t.id).map(String::as_str),
            Some("id-a")
        );
        assert_eq!(db.runs[&run].scene_agents["scene:0"], "id-a");
    }
    for other in ["rival", "newcomer", "newcomer-2"] {
        assert!(fx.next(other).is_none(), "{other}");
    }
    // The real agent is back: its task and the rest of the scene are still its own.
    fx.connect(agent("id-a", "win-a", Os::Windows));
    fx.complete(t, "id-a");
    assert_eq!(fx.drain("id-a").len(), 1);
    assert_eq!(fx.state(&run), RunState::Completed);
}

// ── Per-machine scenes: one VM per machine, leased when it can start ───────────

/// A fresh broadcast over the Windows pool VMs, `scenes` scenes of two phases each; `extra` goes
/// into every scene's `execution`.
fn lanes_yaml(name: &str, extra: &str, scenes: usize) -> String {
    let mut y = format!(
        r#"
name: {name}
description: t
variables: {{}}
parameters: {{}}
actions: []
files: []
scene_preparation: {{}}
machine_profiles:
  all_windows:
    strategy: broadcast
    environments:
      - os: Windows
scenes:
"#
    );
    for i in 0..scenes {
        y.push_str(&format!(
            r#"  - name: s{i}
    execution:
      targets: all_windows
      requires_fresh_machine: true
      {extra}
    phases:
      - Wait
      - Wait
"#
        ));
    }
    y
}

fn started(fx: &Fx, yaml: &str, name: &str) -> String {
    fx.add_scenario(yaml);
    fx.service
        .start_scenario_with_lab(name.into(), None)
        .unwrap()
}

#[tokio::test]
async fn a_cap_of_one_runs_the_machines_one_after_the_other_in_one_run() {
    let fx = Fx::bare(true);
    let run = started(
        &fx,
        &lanes_yaml("lanes-cap", "max_parallel: 1", 1),
        "lanes-cap",
    );
    fx.tick().await;
    assert_eq!(fx.calls(), vec!["reset 3001 Init"], "only one VM at a time");
    assert!(fx.lease_state(3002).is_none());

    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    assert_eq!(fx.drain("id-a").len(), 2, "both phases of its lane");
    fx.tick().await; // its VM is released
    fx.tick().await; // and the next machine's is leased
    let calls = fx.calls();
    let stop = calls
        .iter()
        .position(|c| c == "stop 3001")
        .expect("3001 stopped");
    let next = calls
        .iter()
        .position(|c| c == "reset 3002 Init")
        .expect("3002 leased once 3001 was free");
    assert!(stop < next, "{calls:?}");

    fx.connect(agent("id-b", "win-b", Os::Windows));
    assert_eq!(fx.drain("id-b").len(), 2);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[tokio::test]
async fn a_machine_that_is_done_frees_its_vm_while_the_others_are_still_at_the_start() {
    let fx = Fx::bare(true);
    let run = started(&fx, &lanes_yaml("lanes-free", "", 1), "lanes-free");
    fx.tick().await;
    assert!(fx.calls().contains(&"reset 3001 Init".to_string()));
    assert!(fx.calls().contains(&"reset 3002 Init".to_string()));
    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));

    // id-a runs both phases although id-b has not started its first.
    assert_eq!(fx.drain("id-a").len(), 2);
    fx.tick().await;
    assert!(fx.calls().contains(&"stop 3001".to_string()));
    assert_eq!(
        fx.lease_state(3002),
        Some(LeaseState::Bound),
        "id-b keeps its VM"
    );
    assert_eq!(fx.state(&run), RunState::Running);

    assert_eq!(fx.drain("id-b").len(), 2);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[tokio::test]
async fn per_machine_false_keeps_every_machine_in_lock_step() {
    let fx = Fx::bare(true);
    let run = started(
        &fx,
        &lanes_yaml("lanes-lock", "per_machine: false", 1),
        "lanes-lock",
    );
    fx.tick().await;
    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));
    assert_eq!(
        fx.drain("id-a").len(),
        1,
        "phase 2 waits for id-b's phase 1"
    );
    // Once id-b is done with phase 1, phase 2 is open for everyone: it goes on at once.
    assert_eq!(fx.drain("id-b").len(), 2);
    assert_eq!(fx.drain("id-a").len(), 1);
    assert_eq!(fx.state(&run), RunState::Completed);
}

#[tokio::test]
async fn a_machine_goes_on_to_the_next_scene_while_another_is_still_in_the_first() {
    let fx = Fx::bare(true);
    let run = started(&fx, &lanes_yaml("lanes-two", "", 2), "lanes-two");
    fx.tick().await;
    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    fx.connect(agent("id-b", "win-b", Os::Windows));

    assert_eq!(fx.drain("id-a").len(), 2, "scene 0");
    assert!(fx.next("id-a").is_none(), "scene 1 needs a fresh VM first");
    fx.tick().await; // 3001 released
    fx.tick().await; // 3001 leased again for scene 1
    let calls = fx.calls();
    assert_eq!(
        calls.iter().filter(|c| *c == "reset 3001 Init").count(),
        2,
        "{calls:?}"
    );
    fx.connect(agent("id-a", "WIN-A", Os::Windows));
    assert_eq!(
        fx.drain("id-a").len(),
        2,
        "scene 1, with id-b still in scene 0"
    );
    assert_eq!(fx.state(&run), RunState::Running);

    assert_eq!(fx.drain("id-b").len(), 2, "its scene 0");
    fx.tick().await;
    fx.tick().await;
    fx.connect(agent("id-b", "win-b", Os::Windows));
    assert_eq!(fx.drain("id-b").len(), 2, "its scene 1");
    assert_eq!(fx.state(&run), RunState::Completed);
}
