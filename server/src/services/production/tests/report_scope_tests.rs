//! A task counts for the agent it is pinned to (or that reported it), never as "pending" for
//! the other agents of a broadcast scene.
use super::super::*;
use crate::repository::memory::{Database, MemoryRepository, RunState};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    err::MoxidizeError,
    scenario::TestScenario,
    tasks::AgentTaskResult,
};

const SCENARIO: &str = r#"
name: two-agents
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
machine_profiles:
  both:
    strategy: broadcast
    environments:
      - os: Linux
scenes:
  - name: s
    execution:
      targets: both
    phases:
      - Wait
      - Wait
"#;

fn agent(id: &str) -> ConnectAgent {
    ConnectAgent {
        id: id.into(),
        hostname: format!("host-{id}"),
        os: Os::Linux,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    }
}

/// Runs the broadcast scenario on a1 and a2; `fail_on` makes that agent's tasks fail.
fn run_on_two_agents(fail_on: Option<&str>) -> (Database, String) {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(agent("a1"));
    service.register_new_agent(agent("a2"));
    let run_id = service
        .start_scenario_with_lab("two-agents".into(), None)
        .unwrap();
    for _ in 0..40 {
        let mut any = false;
        for id in ["a1", "a2"] {
            if let Some(task) = service.get_next_task_for_agent(id) {
                any = true;
                let mut result = AgentTaskResult::from(task);
                result.agent = id.into();
                result.result = if fail_on == Some(id) {
                    Err(MoxidizeError::Other("boom".into()))
                } else {
                    Ok(())
                };
                service.set_task_as_executed(result);
            }
        }
        if !any {
            break;
        }
    }
    let snapshot = db.lock().unwrap().clone();
    (snapshot, run_id)
}

#[test]
fn a_broadcast_scene_passes_when_every_agent_passes_its_own_tasks() {
    let (db, run_id) = run_on_two_agents(None);
    assert_eq!(db.runs[&run_id].run_state, RunState::Completed);
    let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
    let scene = &report.data.scenes[0];
    assert_eq!(
        (scene.status.as_str(), scene.passed, scene.total),
        ("pass", 2, 2)
    );
    assert_eq!(report.data.status, "pass");
    assert_eq!(
        (report.data.passed_agents, report.data.total_agents),
        (2, 2)
    );
    for task in &scene.tasks {
        assert!(
            task.results.iter().all(|r| r.status == "pass"),
            "{task:?}: another agent's copy must not show as pending"
        );
    }
}

#[test]
fn one_failing_agent_makes_the_scene_partial_not_the_other_one_pending() {
    let (db, run_id) = run_on_two_agents(Some("a2"));
    let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
    let scene = &report.data.scenes[0];
    assert_eq!(
        (scene.status.as_str(), scene.passed, scene.total),
        ("partial", 1, 2)
    );
    assert_eq!(report.data.status, "partial");
}

#[test]
fn a_task_nobody_ran_fails_its_scene() {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(agent("a1"));
    service.register_new_agent(agent("a2"));
    let run_id = service
        .start_scenario_with_lab("two-agents".into(), None)
        .unwrap();
    // Only a1 does anything, and stops after its first task.
    let task = service.get_next_task_for_agent("a1").unwrap();
    let mut result = AgentTaskResult::from(task);
    result.agent = "a1".into();
    result.result = Ok(());
    service.set_task_as_executed(result);
    let snapshot = db.lock().unwrap().clone();
    let report = ProductionService::build_report(&snapshot, Some(&run_id)).unwrap();
    assert_ne!(report.data.scenes[0].status, "pass");
    assert_ne!(report.data.status, "pass");
}

const MOCK_SCENARIO: &str = r#"
name: two-agents-mock
description: t
variables: {}
parameters:
  mock_mode: stub
actions:
  - name: Answer
    action: HttpMock
    parameters:
      match_path: /x
      body: ok
files: []
scene_preparation: {}
machine_profiles:
  both:
    strategy: broadcast
    environments:
      - os: Linux
scenes:
  - name: s
    execution:
      targets: both
    phases:
      - Answer
      - Wait
"#;

/// A mock rule is resolved by the server and filed under `server`: the VMs it was pinned to
/// must not show it as pending.
#[test]
fn a_server_resolved_task_does_not_leave_the_pinned_agents_pending() {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(MOCK_SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(agent("a1"));
    service.register_new_agent(agent("a2"));
    let run_id = service
        .start_scenario_with_lab("two-agents-mock".into(), None)
        .unwrap();
    for _ in 0..40 {
        let mut any = false;
        for id in ["a1", "a2"] {
            if let Some(task) = service.get_next_task_for_agent(id) {
                any = true;
                let mut result = AgentTaskResult::from(task);
                result.agent = id.into();
                result.result = Ok(());
                service.set_task_as_executed(result);
            }
        }
        // The server tick that resolves the server's own tasks (here the mock rule).
        {
            let mut guard = db.lock().unwrap();
            let traffic = service.traffic.lock().unwrap();
            server_tasks::evaluate_open_expectations(&mut guard, &traffic, now_milliseconds());
        }
        if !any && service.get_next_task_for_agent("a1").is_none() {
            break;
        }
    }
    let snapshot = db.lock().unwrap().clone();
    let report = ProductionService::build_report(&snapshot, Some(&run_id)).unwrap();
    let scene = &report.data.scenes[0];
    let mock_rows: Vec<_> = scene
        .tasks
        .iter()
        .filter(|t| t.action == "HttpMock")
        .flat_map(|t| {
            t.results
                .iter()
                .map(|r| (r.agent.as_str(), r.status.as_str()))
        })
        .collect();
    assert!(!mock_rows.is_empty());
    assert!(
        mock_rows.iter().all(|(_, status)| *status == "pass"),
        "{mock_rows:?}"
    );
    assert_eq!(
        (scene.status.as_str(), scene.passed, scene.total),
        ("pass", 2, 2),
        "the server is not a machine of the scene"
    );
    assert_eq!(report.data.status, "pass");
}
