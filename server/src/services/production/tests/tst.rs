use std::sync::{Arc, Mutex};

use moxidize_core::{
    action::TestActionType,
    api::agent::{
        ActiveVm, AgentCapabilities, AgentRole, Arch, ConnectAgent, Os, RoleRuntimeConfig,
        SoftwareVersion, SoftwareVersionReport, VmRestoreRequest, VmSpawnTemplateConfig, VmStatus,
        VmTemplate,
    },
    err::MoxidizeError,
    parameters::{TestParameter, TestParameters},
    scenario::{LaboratoryAgentSlot, LaboratoryConfig, SceneExecutionStrategy, TestScenario},
    tasks::{AgentTask, AgentTaskResult, TaskState},
};

use crate::{
    domains::scenario::CalculatedScenario,
    repository::memory::{ActiveRun, Database, SpawnedVm, VmSpawnerState},
};

use super::super::{ProductionService, ServerServices};

const TEST_RUN_ID: &str = "test-run";

// A current-thread Tokio runtime kept alive for the duration of each test thread.
// ProductionService::new() calls tokio::spawn; without an active runtime it panics.
thread_local! {
    static TEST_RT: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
}

fn mk_service(tasks: Vec<AgentTask>) -> ProductionService {
    TEST_RT.with(|rt| {
        let _guard = rt.enter();
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            db_guard.runs.insert(
                TEST_RUN_ID.to_string(),
                ActiveRun {
                    run_id: TEST_RUN_ID.to_string(),
                    scenario: CalculatedScenario {
                        name: "test".into(),
                        remote_server: None,
                        scenes: Default::default(),
                        tasks,
                        scenario: TestScenario::default(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        ProductionService::new(crate::repository::memory::MemoryRepository::new(
            &db, &scenarios,
        ))
    })
}

fn mk_task(id: u32, requires_fresh_machine: bool) -> AgentTask {
    AgentTask {
        id,
        run_id: TEST_RUN_ID.to_string(),
        trace_id: String::new(),
        scene_id: 0,
        phase_index: 0,
        agent: String::new(),
        limit: 1000,
        preparation: false,
        required_role: AgentRole::RunExecutor,
        required_os: Some(Os::Windows),
        required_agent_id: None,
        binding_key: "scene:0".into(),
        per_machine: Default::default(),
        max_parallel: Default::default(),
        lane: Default::default(),
        machine_variables: Default::default(),
        execution_strategy: SceneExecutionStrategy::Singleton,
        target_environments: Vec::new(),
        requires_fresh_machine,
        critical: false,
        ignore_failure: false,
        retain_installs: false,
        action: TestActionType::Install,
        parameters: TestParameters::new(),
        scenario_context: None,
        state: TaskState::Pending,
    }
}

fn mk_run(run_id: &str, tasks: Vec<AgentTask>) -> ActiveRun {
    ActiveRun {
        run_id: run_id.to_string(),
        scenario: CalculatedScenario {
            name: run_id.into(),
            remote_server: None,
            scenes: Default::default(),
            tasks,
            scenario: TestScenario::default(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn should_not_dispatch_tasks_from_failed_run() {
    let service = mk_service(vec![mk_task(1, false)]);
    service.register_new_agent(ConnectAgent {
        id: "tester-1".into(),
        hostname: "tester-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    service
        .repo
        .db()
        .lock()
        .unwrap()
        .runs
        .get_mut(TEST_RUN_ID)
        .unwrap()
        .transition_state(crate::repository::memory::RunState::Failed)
        .unwrap();

    assert!(service.get_next_task_for_agent("tester-1").is_none());
}

#[test]
fn should_record_result_on_task_run_not_other_run_with_same_task_id() {
    let service = mk_service(Vec::new());
    {
        let mut db = service.repo.db().lock().unwrap();
        db.runs.clear();
        let mut critical = mk_task(3, false);
        critical.run_id = "run-a".into();
        critical.critical = true;
        let mut plain = mk_task(3, false);
        plain.run_id = "run-b".into();
        let mut run_a = mk_run("run-a", vec![critical]);
        run_a.reserved_tasks.insert(3, "agent-1".into());
        db.runs.insert("run-a".into(), run_a);
        db.runs.insert("run-b".into(), mk_run("run-b", vec![plain]));
    }

    service.set_task_as_executed(AgentTaskResult {
        outputs: Default::default(),
        id: 3,
        run_id: "run-b".into(),
        scene_id: 0,
        phase_index: 0,
        agent: "agent-1".into(),
        start: 0,
        end: 1,
        limit: 1000,
        action: TestActionType::Install,
        parameters: TestParameters::new(),
        result: Err(MoxidizeError::Other("boom".into())),
    });

    let db = service.repo.db().lock().unwrap();
    let run_a = db.runs.get("run-a").unwrap();
    let run_b = db.runs.get("run-b").unwrap();
    assert_eq!(
        run_a.run_state,
        crate::repository::memory::RunState::Running,
        "run-a must not be failed by a result that belongs to run-b"
    );
    assert_ne!(
        run_b.run_state,
        crate::repository::memory::RunState::Running,
        "run-b completed its only task and must leave Running"
    );
}

#[test]
fn should_not_assign_fresh_machine_task_without_reservation() {
    let service = mk_service(vec![mk_task(1, true)]);
    service.register_new_agent(ConnectAgent {
        id: "tester-1".into(),
        hostname: "tester-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    assert!(service.get_next_task_for_agent("tester-1").is_none());
}

#[test]
fn should_adopt_reservation_from_same_hostname_on_reenroll() {
    // Regression test: an Uninstall-then-reinstall cycle can wipe the agent's
    // stable id, causing it to self-enroll as a brand new agent. Without
    // reservation adoption, the task it was mid-executing stays reserved to
    // the old (now-dead) id forever, and the scenario queue is stuck.
    let service = mk_service(vec![mk_task(1, false)]);
    service.register_new_agent(ConnectAgent {
        id: "old-machine-id".into(),
        hostname: "workstation-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    // Original identity picks up and gets reserved the only task.
    let task = service.get_next_task_for_agent("old-machine-id");
    assert!(task.is_some());

    // Machine reinstalls, wiping its identity, and reconnects under a new id
    // with the same hostname — it should adopt the orphaned reservation.
    service.register_new_agent(ConnectAgent {
        id: "new-machine-id".into(),
        hostname: "workstation-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    let redispatched = service.get_next_task_for_agent("new-machine-id");
    assert!(
        redispatched.is_some(),
        "new identity should be able to pick up the task orphaned by the old identity"
    );
    assert_eq!(redispatched.unwrap().id, 1);
}

#[test]
fn should_not_assign_task_to_agent_not_matching_lab_slot() {
    use std::collections::BTreeMap;
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario = TestScenario::default();
        let lab = LaboratoryConfig {
            id: "prod".into(),
            agents: vec![LaboratoryAgentSlot {
                role: AgentRole::RunExecutor,
                os: Some(Os::Windows),
                tags: vec!["prod".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let calc =
            crate::domains::scenario::CalculatedScenario::from_scenario(&scenario, Some(&lab));
        db_guard.runs.insert(
            TEST_RUN_ID.into(),
            ActiveRun {
                run_id: TEST_RUN_ID.into(),
                scenario: calc,
                ..Default::default()
            },
        );
        let mut run = db_guard.runs.get_mut(TEST_RUN_ID).unwrap();
        run.scenario.tasks.push(AgentTask {
            id: 1,
            run_id: TEST_RUN_ID.into(),
            trace_id: String::new(),
            scene_id: 0,
            phase_index: 0,
            agent: String::new(),
            limit: 1000,
            preparation: false,
            required_role: AgentRole::RunExecutor,
            required_os: Some(Os::Windows),
            required_agent_id: None,
            binding_key: "scene:0".into(),
            per_machine: Default::default(),
            max_parallel: Default::default(),
            lane: Default::default(),
            machine_variables: Default::default(),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            retain_installs: false,
            action: TestActionType::Install,
            parameters: TestParameters::new(),
            scenario_context: None,
            state: TaskState::Pending,
        });
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = crate::services::production::ProductionService::new(
        crate::repository::memory::MemoryRepository::new(&db, &scenarios),
    );

    service.register_new_agent(ConnectAgent {
        id: "untagged".into(),
        hostname: "untagged".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    assert!(service.get_next_task_for_agent("untagged").is_none());

    service.register_new_agent(ConnectAgent {
        id: "prod-agent".into(),
        hostname: "prod-agent".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.2".into(),
        os_version: String::new(),
        tags: vec!["prod".into()],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    assert!(service.get_next_task_for_agent("prod-agent").is_some());
}

#[test]
fn should_start_run_with_lab_context() {
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: lab-run-test
description: test
variables: {}
parameters:
  version: "1.0"
actions: []
files: []
scene_preparation: {}
scenes: []
laboratories:
  - id: staging
    overrides:
      version: "2.0"
"#,
        )
        .unwrap();
        db_guard.scenarios.insert(scenario.name.clone(), scenario);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = crate::services::production::ProductionService::new(
        crate::repository::memory::MemoryRepository::new(&db, &scenarios),
    );

    let run_id = service
        .start_scenario_with_lab("lab-run-test".into(), Some("staging".into()))
        .unwrap();
    let db_guard = db.lock().unwrap();
    let run = db_guard.runs.get(&run_id).unwrap();
    assert_eq!(run.scenario.lab_id, Some("staging".into()));
    assert!(run.scenario.lab.is_some());
}

#[test]
fn should_start_run_without_lab_for_backward_compat() {
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: no-lab-test
description: test
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes: []
"#,
        )
        .unwrap();
        db_guard.scenarios.insert(scenario.name.clone(), scenario);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = crate::services::production::ProductionService::new(
        crate::repository::memory::MemoryRepository::new(&db, &scenarios),
    );

    let run_id = service
        .start_scenario_with_lab("no-lab-test".into(), None)
        .unwrap();
    let db_guard = db.lock().unwrap();
    let run = db_guard.runs.get(&run_id).unwrap();
    assert_eq!(run.scenario.lab_id, None);
    assert!(run.scenario.lab.is_none());
}

#[test]
fn vm_spawner_receives_spawn_task_when_fresh_machine_needed() {
    let service = mk_service(vec![mk_task(2, true)]);
    service.register_new_agent(ConnectAgent {
        id: "spawner-1".into(),
        hostname: "spawner-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::VmSpawner,
        capabilities: AgentCapabilities {
            vm_templates: vec![VmTemplate {
                id: "win-template".into(),
                os: Os::Windows,
                tags: Vec::new(),
            }],
            ..Default::default()
        },
    });

    let task = service.get_next_task_for_agent("spawner-1").unwrap();
    assert_eq!(task.action, TestActionType::SpawnVm);
    assert_eq!(task.required_role, AgentRole::VmSpawner);
}

#[test]
fn should_pop_queued_restore_request_for_spawner() {
    let service = mk_service(vec![]);
    {
        let mut db = service.repo.db().lock().unwrap();
        db.pending_restores
            .entry("spawner-1".to_string())
            .or_default()
            .push_back(VmRestoreRequest {
                vm_id: "vm-1".into(),
                snapshot_name: "base".into(),
            });
    }

    let first = service.next_restore_for_spawner("spawner-1");
    assert!(matches!(
        first,
        Some(VmRestoreRequest { ref vm_id, ref snapshot_name })
            if vm_id == "vm-1" && snapshot_name == "base"
    ));

    let second = service.next_restore_for_spawner("spawner-1");
    assert!(second.is_none());
}

// ROLE_DEFAULT_CONFIGS is process-wide state read by
// matching::resolve_role_runtime_config; cargo runs this file's tests on
// separate threads by default, so any test touching it must hold this
// lock for its whole body (same pattern as agent/src/auth.rs's env tests).
static ROLE_CONFIG_ENV_LOCK: Mutex<()> = Mutex::new(());

fn with_vm_spawner_role_config<T>(f: impl FnOnce() -> T) -> T {
    let _guard = ROLE_CONFIG_ENV_LOCK.lock().unwrap();
    let configs = vec![RoleRuntimeConfig {
        role: AgentRole::VmSpawner,
        vm_spawn_templates: vec![
            VmSpawnTemplateConfig {
                id: "win-template-with-snapshot".into(),
                os: Os::Windows,
                command: "spawn.ps1".into(),
                tags: Vec::new(),
                base_snapshot: Some("golden".into()),
            },
            VmSpawnTemplateConfig {
                id: "win-template-no-snapshot".into(),
                os: Os::Windows,
                command: "spawn.ps1".into(),
                tags: Vec::new(),
                base_snapshot: None,
            },
        ],
        build_commands: Vec::new(),
    }];
    std::env::set_var(
        "ROLE_DEFAULT_CONFIGS",
        serde_json::to_string(&configs).unwrap(),
    );
    let result = f();
    std::env::remove_var("ROLE_DEFAULT_CONFIGS");
    result
}

fn mk_vm_spawner_service_with_freeable_vm(template_id: &str) -> ProductionService {
    let service = mk_service(vec![mk_task(20, false)]);
    service.register_new_agent(ConnectAgent {
        id: "spawner-1".into(),
        hostname: "spawner-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::VmSpawner,
        capabilities: AgentCapabilities::default(),
    });
    {
        let mut db = service.repo.db().lock().unwrap();
        db.vm_pool.insert(
            "spawner-1".to_string(),
            VmSpawnerState {
                spawner_id: "spawner-1".into(),
                max_capacity: 1,
                active_vms: vec![ActiveVm {
                    vm_id: "vm-1".into(),
                    template_id: template_id.into(),
                    agent_id: None,
                    status: VmStatus::Ready,
                }],
            },
        );
        let run = db.runs.get_mut(TEST_RUN_ID).unwrap();
        run.reserved_tasks.insert(20, "tester-1".into());
        run.spawned_vms.push(SpawnedVm {
            spawner_id: "spawner-1".into(),
            vm_id: "vm-1".into(),
            template_id: template_id.into(),
        });
    }
    service
}

#[test]
fn should_record_spawned_vm_on_run_from_spawn_result() {
    let service = mk_service(vec![mk_task(1, false)]);
    let mut parameters = TestParameters::new();
    parameters.insert("target_task_id", TestParameter::U64(1));
    parameters.insert("template_id", TestParameter::Text("tpl".into()));
    parameters.insert("vm_id", TestParameter::Text("vm-9".into()));

    service.set_task_as_executed(AgentTaskResult {
        outputs: Default::default(),
        id: super::super::SPAWN_TASK_OFFSET + 1,
        run_id: TEST_RUN_ID.to_string(),
        scene_id: 0,
        phase_index: 0,
        agent: "spawner-1".into(),
        start: 0,
        end: 1,
        limit: 1000,
        action: TestActionType::SpawnVm,
        parameters,
        result: Ok(()),
    });

    let db = service.repo.db().lock().unwrap();
    let spawned = &db.runs.get(TEST_RUN_ID).unwrap().spawned_vms;
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].spawner_id, "spawner-1");
    assert_eq!(spawned[0].vm_id, "vm-9");
    assert_eq!(spawned[0].template_id, "tpl");
}

#[test]
fn should_release_spawned_vm_when_run_is_stopped() {
    with_vm_spawner_role_config(|| {
        let service = mk_vm_spawner_service_with_freeable_vm("win-template-no-snapshot");

        service.stop_run(TEST_RUN_ID).unwrap();

        let db = service.repo.db().lock().unwrap();
        let deprovisions = db
            .pending_deprovisions
            .get("spawner-1")
            .cloned()
            .unwrap_or_default();
        assert_eq!(deprovisions.len(), 1);
        assert_eq!(deprovisions[0], "vm-1");
    });
}

#[test]
fn should_queue_restore_not_deprovision_when_template_has_base_snapshot() {
    with_vm_spawner_role_config(|| {
        let service = mk_vm_spawner_service_with_freeable_vm("win-template-with-snapshot");
        service.set_task_as_executed(AgentTaskResult {
            outputs: Default::default(),
            id: 20,
            run_id: TEST_RUN_ID.to_string(),
            scene_id: 0,
            phase_index: 0,
            agent: "tester-1".into(),
            start: 0,
            end: 1,
            limit: 1000,
            action: TestActionType::Wait,
            parameters: TestParameters::new(),
            result: Ok(()),
        });

        let db = service.repo.db().lock().unwrap();
        let restores = db
            .pending_restores
            .get("spawner-1")
            .cloned()
            .unwrap_or_default();
        assert_eq!(restores.len(), 1);
        assert_eq!(restores[0].vm_id, "vm-1");
        assert_eq!(restores[0].snapshot_name, "golden");
        assert!(db
            .pending_deprovisions
            .get("spawner-1")
            .map(|q| q.is_empty())
            .unwrap_or(true));
    });
}

#[test]
fn should_still_queue_deprovision_when_template_has_no_base_snapshot() {
    with_vm_spawner_role_config(|| {
        let service = mk_vm_spawner_service_with_freeable_vm("win-template-no-snapshot");
        service.set_task_as_executed(AgentTaskResult {
            outputs: Default::default(),
            id: 20,
            run_id: TEST_RUN_ID.to_string(),
            scene_id: 0,
            phase_index: 0,
            agent: "tester-1".into(),
            start: 0,
            end: 1,
            limit: 1000,
            action: TestActionType::Wait,
            parameters: TestParameters::new(),
            result: Ok(()),
        });

        let db = service.repo.db().lock().unwrap();
        let deprovisions = db
            .pending_deprovisions
            .get("spawner-1")
            .cloned()
            .unwrap_or_default();
        assert_eq!(deprovisions.len(), 1);
        assert_eq!(deprovisions[0], "vm-1");
        assert!(db
            .pending_restores
            .get("spawner-1")
            .map(|q| q.is_empty())
            .unwrap_or(true));
    });
}

#[test]
fn should_reserve_pending_spawn_task_for_new_tester() {
    let service = mk_service(vec![mk_task(3, true)]);
    {
        let mut db = service.repo.db().lock().unwrap();
        db.runs.get_mut(TEST_RUN_ID).unwrap().pending_spawns.insert(
            3,
            crate::repository::memory::PendingSpawnRequest {
                task_id: 3,
                spawn_task_id: 1_000_000_003,
                spawner_id: "spawner-1".into(),
                template_id: "win-template".into(),
                required_os: Some(Os::Windows),
                created_at: 0,
            },
        );
    }

    service.register_new_agent(ConnectAgent {
        id: "tester-new".into(),
        hostname: "tester-new".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    let db = service.repo.db().lock().unwrap();
    let run = db.runs.get(TEST_RUN_ID).unwrap();
    assert_eq!(
        run.reserved_tasks.get(&3).map(|v| v.as_str()),
        Some("tester-new")
    );
    assert!(!run.pending_spawns.contains_key(&3));
}

#[test]
fn should_fail_task_when_pending_spawn_times_out() {
    let service = mk_service(vec![mk_task(4, true)]);
    {
        let mut db = service.repo.db().lock().unwrap();
        db.runs.get_mut(TEST_RUN_ID).unwrap().pending_spawns.insert(
            4,
            crate::repository::memory::PendingSpawnRequest {
                task_id: 4,
                spawn_task_id: 1_000_000_004,
                spawner_id: "spawner-1".into(),
                template_id: "win-template".into(),
                required_os: Some(Os::Windows),
                created_at: 0,
            },
        );
    }
    service.register_new_agent(ConnectAgent {
        id: "spawner-1".into(),
        hostname: "spawner-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::VmSpawner,
        capabilities: AgentCapabilities {
            vm_templates: vec![VmTemplate {
                id: "win-template".into(),
                os: Os::Windows,
                tags: Vec::new(),
            }],
            ..Default::default()
        },
    });

    assert!(service.get_next_task_for_agent("spawner-1").is_none());
    let db = service.repo.db().lock().unwrap();
    let run = db.runs.get(TEST_RUN_ID).unwrap();
    assert!(!run.pending_spawns.contains_key(&4));
    let state = run.state.get("spawner-1").unwrap();
    let result = state.results.get(&4).unwrap();
    assert!(result.result.is_err());
}

#[test]
fn should_fail_waiting_task_when_spawn_task_fails() {
    let service = mk_service(vec![mk_task(5, true)]);
    {
        let mut db = service.repo.db().lock().unwrap();
        let run = db.runs.get_mut(TEST_RUN_ID).unwrap();
        run.pending_spawns.insert(
            5,
            crate::repository::memory::PendingSpawnRequest {
                task_id: 5,
                spawn_task_id: 1_000_000_005,
                spawner_id: "spawner-1".into(),
                template_id: "win-template".into(),
                required_os: Some(Os::Windows),
                created_at: 0,
            },
        );
        run.reserved_tasks.insert(1_000_000_005, "spawner-1".into());
    }
    let mut parameters = TestParameters::new();
    parameters.insert("target_task_id", TestParameter::U64(5));
    service.set_task_as_executed(AgentTaskResult {
        outputs: Default::default(),
        id: 1_000_000_005,
        run_id: TEST_RUN_ID.to_string(),
        scene_id: 0,
        phase_index: 0,
        agent: "spawner-1".into(),
        start: 0,
        end: 1,
        limit: 60_000,
        action: TestActionType::SpawnVm,
        parameters,
        result: Err(MoxidizeError::Other("hypervisor error".into())),
    });

    let db = service.repo.db().lock().unwrap();
    let run = db.runs.get(TEST_RUN_ID).unwrap();
    assert!(!run.pending_spawns.contains_key(&5));
    let state = run.state.get("spawner-1").unwrap();
    let result = state.results.get(&5).unwrap();
    assert!(result.result.is_err());
}

#[test]
fn should_assign_tasks_in_queue_order_for_single_agent() {
    let service = mk_service(vec![
        mk_task(10, false),
        mk_task(11, false),
        mk_task(12, false),
    ]);
    service.register_new_agent(ConnectAgent {
        id: "tester-queue".into(),
        hostname: "tester-queue".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    let first = service.get_next_task_for_agent("tester-queue").unwrap();
    assert_eq!(first.id, 10);

    service.set_task_as_executed(AgentTaskResult {
        outputs: Default::default(),
        id: first.id,
        run_id: TEST_RUN_ID.to_string(),
        scene_id: first.scene_id,
        phase_index: first.phase_index,
        agent: "tester-queue".into(),
        start: 0,
        end: 1,
        limit: first.limit,
        action: first.action,
        parameters: first.parameters,
        result: Ok(()),
    });

    let second = service.get_next_task_for_agent("tester-queue").unwrap();
    assert_eq!(second.id, 11);
}

#[test]
fn should_clear_required_agent_and_reassign_after_remove_agent() {
    let task = AgentTask {
        id: 20,
        run_id: TEST_RUN_ID.to_string(),
        trace_id: String::new(),
        scene_id: 1,
        phase_index: 0,
        agent: String::new(),
        limit: 1000,
        preparation: false,
        required_role: AgentRole::RunExecutor,
        required_os: Some(Os::Windows),
        required_agent_id: Some("agent-a".into()),
        binding_key: "scene:1:agent:agent-a".into(),
        per_machine: Default::default(),
        max_parallel: Default::default(),
        lane: Default::default(),
        machine_variables: Default::default(),
        execution_strategy: SceneExecutionStrategy::Broadcast,
        target_environments: Vec::new(),
        requires_fresh_machine: false,
        critical: false,
        ignore_failure: false,
        retain_installs: false,
        action: TestActionType::Install,
        parameters: TestParameters::new(),
        scenario_context: None,
        state: TaskState::Pending,
    };
    let service = mk_service(vec![task]);

    service.register_new_agent(ConnectAgent {
        id: "agent-a".into(),
        hostname: "agent-a".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    service.register_new_agent(ConnectAgent {
        id: "agent-b".into(),
        hostname: "agent-b".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.2".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    service.remove_agent("agent-a").unwrap();

    let reassigned = service.get_next_task_for_agent("agent-b").unwrap();
    assert_eq!(reassigned.id, 20);

    let db = service.repo.db().lock().unwrap();
    let run = db.runs.get(TEST_RUN_ID).unwrap();
    let stored_task = run.scenario.tasks.iter().find(|t| t.id == 20).unwrap();
    assert_eq!(stored_task.required_agent_id, None);
    assert_eq!(stored_task.binding_key, "scene:1");
    assert!(!db.registered_agents.contains_key("agent-a"));
}

#[test]
fn should_remove_scene_binding_and_requeue_for_other_agent() {
    let service = mk_service(vec![mk_task(30, false)]);
    service.register_new_agent(ConnectAgent {
        id: "agent-a".into(),
        hostname: "agent-a".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    service.register_new_agent(ConnectAgent {
        id: "agent-b".into(),
        hostname: "agent-b".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.2".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    {
        let mut db = service.repo.db().lock().unwrap();
        let run = db.runs.get_mut(TEST_RUN_ID).unwrap();
        run.scene_agents.insert("scene:0".into(), "agent-a".into());
    }

    service.remove_agent("agent-a").unwrap();
    let next = service.get_next_task_for_agent("agent-b").unwrap();
    assert_eq!(next.id, 30);
}

#[test]
fn should_store_reported_versions_for_detector() {
    let service = mk_service(Vec::new());
    let inserted = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 1,
                observed_at: 123,
                versions: vec![SoftwareVersion {
                    software: "MyApp".into(),
                    version: "1.2.3".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(inserted.len(), 1);
    assert_eq!(inserted[0].software, "myapp");

    let db = service.repo.db().lock().unwrap();
    let v = db
        .software_versions
        .get("detector-1")
        .and_then(|m| m.get("myapp"))
        .cloned()
        .unwrap();
    assert_eq!(v.version, "1.2.3");
}

#[test]
fn should_ignore_duplicate_or_older_report_id() {
    let service = mk_service(Vec::new());
    let first = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 5,
                observed_at: 1,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "2.0.0".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(first.len(), 1);

    let dup = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 5,
                observed_at: 2,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "2.0.1".into(),
                }],
            },
        )
        .unwrap();
    assert!(dup.is_empty());

    let db = service.repo.db().lock().unwrap();
    let v = db
        .software_versions
        .get("detector-1")
        .and_then(|m| m.get("myapp"))
        .cloned()
        .unwrap();
    assert_eq!(v.version, "2.0.0");
}

#[test]
fn should_resolve_triggered_environments_on_matching_version() {
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes: []
"#,
        )
        .unwrap();
        db_guard.scenarios.insert(scenario.name.clone(), scenario);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
        &db, &scenarios,
    ));

    let inserted = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 10,
                observed_at: 1,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "1.2.7".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(inserted.len(), 1);

    let db = service.repo.db().lock().unwrap();
    assert_eq!(db.triggered_scenarios.len(), 1);
    assert_eq!(db.triggered_scenarios[0].scenario, "Triggered Scenario");
    assert_eq!(
        db.triggered_scenarios[0].environments,
        vec!["windows-lts".to_string()]
    );
    assert_eq!(db.pending_trigger_runs.len(), 1);
    assert_eq!(db.pending_trigger_runs[0].environment, "windows-lts");
}

#[test]
fn should_activate_triggered_run_when_server_is_idle() {
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes:
  - name: Install Scene
    execution:
      os: Windows
      requires_fresh_machine: false
    phases:
      - Install
"#,
        )
        .unwrap();
        db_guard.scenarios.insert(scenario.name.clone(), scenario);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
        &db, &scenarios,
    ));

    service.register_new_agent(ConnectAgent {
        id: "tester-1".into(),
        hostname: "tester-1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: Vec::new(),
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    let inserted = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 10,
                observed_at: 1,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "1.2.7".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(inserted.len(), 1);

    let task = service.get_next_task_for_agent("tester-1").unwrap();
    assert_eq!(task.action, TestActionType::Install);
    assert_eq!(task.required_os, Some(Os::Windows));
    assert_eq!(task.required_role, AgentRole::RunExecutor);

    let db = service.repo.db().lock().unwrap();
    assert!(db.runs.values().any(|r| r.active_trigger_run.is_some()));
    assert!(db.pending_trigger_runs.is_empty());
    let run = db
        .runs
        .values()
        .find(|r| r.active_trigger_run.is_some())
        .unwrap();
    assert!(run.created_at > 0, "timeouts need a creation time");
    assert!(
        !run.pending_queue.is_empty(),
        "the phase queue must be built"
    );
    let version = run
        .scenario
        .scenario
        .parameters
        .global
        .get("trigger_version");
    assert!(matches!(version, Some(TestParameter::Text(v)) if v == "1.2.7"));
}

#[test]
fn should_not_enqueue_same_trigger_inside_cooldown_window() {
    let db = Arc::new(Mutex::new(Database::default()));
    {
        let mut db_guard = db.lock().unwrap();
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    cooldown: 300s
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes: []
"#,
        )
        .unwrap();
        db_guard.scenarios.insert(scenario.name.clone(), scenario);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
        &db, &scenarios,
    ));

    let first = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 1,
                observed_at: 1,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "1.2.7".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(first.len(), 1);

    let second = service
        .report_agent_versions(
            "detector-1",
            SoftwareVersionReport {
                report_id: 2,
                observed_at: 2,
                versions: vec![SoftwareVersion {
                    software: "myapp".into(),
                    version: "1.2.7".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(second.len(), 1);

    let db = service.repo.db().lock().unwrap();
    assert_eq!(db.triggered_scenarios.len(), 1);
    assert_eq!(db.pending_trigger_runs.len(), 1);
}

#[test]
fn quick_run_rejects_oversized_inline_scenario() {
    let service = mk_service(Vec::new());
    let big = "x".repeat(super::super::MAX_INLINE_SCENARIO_BYTES + 1);
    let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
        inline_scenario: Some(big),
        ..Default::default()
    });
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("byte limit"));
}

#[test]
fn quick_run_rejects_too_many_parameter_overrides() {
    let service = mk_service(Vec::new());
    let overrides: std::collections::BTreeMap<String, String> = (0
        ..=super::super::MAX_OVERRIDE_ENTRIES)
        .map(|i| (format!("key{i}"), "v".into()))
        .collect();
    let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
        parameter_overrides: overrides,
        ..Default::default()
    });
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("exceeds limit"));
}

#[test]
fn quick_run_rejects_oversized_override_value() {
    let service = mk_service(Vec::new());
    let big_value = "v".repeat(super::super::MAX_OVERRIDE_VALUE_LEN + 1);
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert("key".to_string(), big_value);
    let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
        parameter_overrides: overrides,
        ..Default::default()
    });
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("byte limit"));
}

#[test]
fn should_recover_scenarios_after_read_lock_poisoning() {
    let known_name = "known-scenario";
    let scenarios = Arc::new(std::sync::RwLock::new(vec![TestScenario {
        name: known_name.to_string(),
        ..Default::default()
    }]));

    let poison_scenarios = scenarios.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poison_scenarios.write().unwrap();
        panic!("deliberately poisoning the scenarios RwLock");
    })
    .join();
    assert!(scenarios.is_poisoned());

    let db = Arc::new(Mutex::new(Database::default()));
    let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
        &db, &scenarios,
    ));

    let result = service.get_scenario(known_name);
    assert_eq!(result.unwrap().name, known_name);
}
